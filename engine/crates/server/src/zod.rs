//! The tool input schemas, checked with the rules, issues, messages and defaults of the Node
//! server's zod schemas.
//!
//! Adapted from `zod` 4.6.7 (`v4/core/schemas.js`, `v4/core/checks.js`, `v4/core/util.js` and
//! `v4/locales/en.js`), the parser the Node server runs on every `tools/call`, and from the
//! schemas under `src/hoi4_agent_tools/schemas/`, commit b55a8aad. The schemas themselves are not
//! retyped: `scripts/export-node-surface.ts` writes each tool's zod definition as a node table into
//! `fixtures/node-surface.json`, and this module runs that table. Refinements and transforms are
//! functions in zod; they are ported by hand in [`crate::refinements`], keyed by the id the export
//! gives them. JavaScript's `undefined` is `None`.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::refinements::{self, Refinement};

/// The issue code of a check that threw instead of adding an issue: the message is the error's.
pub const THROWN: &str = "thrown";

/// One step of an issue path: an object key or an array index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}

impl PathSegment {
    pub fn text(&self) -> String {
        match self {
            Self::Key(key) => key.clone(),
            Self::Index(index) => index.to_string(),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Key(key) => Value::String(key.clone()),
            Self::Index(index) => Value::from(*index),
        }
    }
}

/// One finalized zod issue: the fields the argument errors read.
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub code: String,
    pub path: Vec<PathSegment>,
    pub message: String,
    /// zod's `continue`: `None` aborts the checks that follow, `Some(true)` does not.
    pub proceed: Option<bool>,
    /// `unrecognized_keys`.
    pub keys: Vec<String>,
    /// `invalid_value`.
    pub values: Vec<Value>,
    /// `invalid_union`: the issues of each alternative, paths relative to the union.
    pub errors: Vec<Vec<Issue>>,
}

impl Issue {
    pub fn new(code: &str, message: String, proceed: Option<bool>) -> Self {
        Self { code: code.to_owned(), path: Vec::new(), message, proceed, keys: Vec::new(), values: Vec::new(), errors: Vec::new() }
    }

    /// The issue as zod lists it in an error.
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("code".to_owned(), Value::String(self.code.clone()));
        if !self.values.is_empty() {
            out.insert("values".to_owned(), Value::Array(self.values.clone()));
        }
        if !self.keys.is_empty() {
            out.insert("keys".to_owned(), self.keys.iter().cloned().map(Value::String).collect());
        }
        out.insert("path".to_owned(), self.path.iter().map(PathSegment::to_value).collect());
        out.insert("message".to_owned(), Value::String(self.message.clone()));
        Value::Object(out)
    }

    /// A `custom` issue as a refinement raises it, with a message and a path below the value.
    pub fn custom(message: impl Into<String>, path: Vec<PathSegment>) -> Self {
        Self { path, ..Self::new("custom", message.into(), Some(true)) }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RegexSource {
    pub source: String,
    pub flags: String,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Check {
    pub check: String,
    #[serde(default)]
    pub minimum: Option<f64>,
    #[serde(default)]
    pub maximum: Option<f64>,
    #[serde(default)]
    pub length: Option<f64>,
    #[serde(default)]
    pub inclusive: Option<bool>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub value: Option<Value>,
    #[serde(default)]
    pub pattern: Option<RegexSource>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub abort: Option<bool>,
    #[serde(default, rename = "fn")]
    pub function: Option<String>,
    #[serde(default)]
    pub path: Option<Vec<Value>>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub suffix: Option<String>,
    #[serde(default)]
    pub includes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub checks: Vec<Check>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub pattern: Option<RegexSource>,
    #[serde(default)]
    pub shape: Option<Map<String, Value>>,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub catchall: Option<usize>,
    #[serde(default)]
    pub element: Option<usize>,
    #[serde(default)]
    pub items: Vec<usize>,
    #[serde(default)]
    pub rest: Option<usize>,
    #[serde(default)]
    pub options: Vec<usize>,
    #[serde(default)]
    pub discriminator: Option<String>,
    #[serde(default)]
    pub union_fallback: Option<bool>,
    #[serde(default)]
    pub key_type: Option<usize>,
    #[serde(default)]
    pub value_type: Option<usize>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub values: Option<Vec<Value>>,
    #[serde(default)]
    pub inner: Option<usize>,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub default_undefined: bool,
    #[serde(default, rename = "in")]
    pub input: Option<usize>,
    #[serde(default, rename = "out")]
    pub output: Option<usize>,
    #[serde(default, rename = "fn")]
    pub function: Option<String>,
}

/// The node table of every tool's input schema.
#[derive(Debug, Deserialize)]
pub struct SchemaTable {
    pub roots: BTreeMap<String, usize>,
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opt {
    Optional,
    Defaulted,
}

/// What a schema made of the input: the parsed value and the issues.
#[derive(Debug, Default)]
pub struct Payload {
    pub value: Option<Value>,
    pub issues: Vec<Issue>,
    pub aborted: bool,
}

impl Payload {
    fn of(value: Option<Value>) -> Self {
        Self { value, issues: Vec::new(), aborted: false }
    }
}

fn aborted(payload: &Payload, start: usize) -> bool {
    payload.aborted || payload.issues[start.min(payload.issues.len())..].iter().any(|issue| issue.proceed != Some(true))
}

fn explicitly_aborted(payload: &Payload) -> bool {
    payload.aborted || payload.issues.iter().any(|issue| issue.proceed == Some(false))
}

/// A number as JavaScript's `String(number)` writes it.
pub fn js_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{value:.0}")
    } else if value.is_nan() {
        "NaN".to_owned()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity".to_owned() } else { "-Infinity".to_owned() }
    } else {
        let text = format!("{value}");
        if text.contains('e') { text.replace("e", "e+").replace("e+-", "e-") } else { text }
    }
}

/// `util.stringifyPrimitive`: strings in double quotes, the rest as JavaScript writes them.
fn stringify_primitive(value: &Value) -> String {
    match value {
        Value::String(text) => format!("\"{text}\""),
        Value::Number(number) => js_number(number.as_f64().unwrap_or(f64::NAN)),
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        other => other.to_string(),
    }
}

fn parsed_type(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// The keys of an object in the order JavaScript's `for...in` yields them: array indices first,
/// ascending, then the rest in insertion order.
pub fn js_keys(object: &Map<String, Value>) -> Vec<String> {
    let mut indices: Vec<(u32, &String)> = Vec::new();
    let mut rest = Vec::new();
    for key in object.keys() {
        match key.parse::<u32>() {
            Ok(index) if index != u32::MAX && index.to_string() == *key => indices.push((index, key)),
            _ => rest.push(key.clone()),
        }
    }
    indices.sort_by_key(|(index, _)| *index);
    indices.into_iter().map(|(_, key)| key.clone()).chain(rest).collect()
}

fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Lengths as zod measures them: strings in code points, arrays in items.
fn measured_length(value: &Value) -> Option<(f64, &'static str)> {
    match value {
        Value::String(text) => Some((text.chars().count() as f64, "string")),
        Value::Array(items) => Some((items.len() as f64, "array")),
        _ => None,
    }
}

fn sizing(origin: &str) -> Option<&'static str> {
    match origin {
        "string" => Some("characters"),
        "array" | "set" => Some("items"),
        "file" => Some("bytes"),
        "map" => Some("entries"),
        _ => None,
    }
}

fn too_big_message(origin: &str, maximum: f64, inclusive: bool, exact: bool) -> String {
    let adjective = if exact {
        "exactly "
    } else if inclusive {
        "<="
    } else {
        "<"
    };
    match sizing(origin) {
        Some(unit) => format!("Too big: expected {origin} to have {adjective}{} {unit}", js_number(maximum)),
        None => format!("Too big: expected {origin} to be {adjective}{}", js_number(maximum)),
    }
}

fn too_small_message(origin: &str, minimum: f64, inclusive: bool, exact: bool) -> String {
    let adjective = if exact {
        "exactly "
    } else if inclusive {
        ">="
    } else {
        ">"
    };
    match sizing(origin) {
        Some(unit) => format!("Too small: expected {origin} to have {adjective}{} {unit}", js_number(minimum)),
        None => format!("Too small: expected {origin} to be {adjective}{}", js_number(minimum)),
    }
}

fn invalid_type(expected: &str, input: Option<&Value>, own: Option<&str>) -> Issue {
    let message = own.map(str::to_owned).unwrap_or_else(|| format!("Invalid input: expected {expected}, received {}", parsed_type(input)));
    Issue::new("invalid_type", message, None)
}

fn invalid_value(values: &[Value], own: Option<&str>) -> Issue {
    let message = own.map(str::to_owned).unwrap_or_else(|| {
        if values.len() == 1 {
            format!("Invalid input: expected {}", stringify_primitive(&values[0]))
        } else {
            format!("Invalid option: expected one of {}", values.iter().map(stringify_primitive).collect::<Vec<_>>().join("|"))
        }
    });
    Issue { values: values.to_vec(), ..Issue::new("invalid_value", message, None) }
}

/// Translates a JavaScript pattern to the Rust regex dialect: `\d` and `\w` keep their ASCII
/// meaning, the `i` flag becomes an inline flag.
fn translate_pattern(source: &RegexSource) -> String {
    let mut out = String::new();
    let mut chars = source.source.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\\' {
            match chars.next() {
                Some('d') => out.push_str("[0-9]"),
                Some('D') => out.push_str("[^0-9]"),
                Some('w') => out.push_str("[A-Za-z0-9_]"),
                Some('W') => out.push_str("[^A-Za-z0-9_]"),
                Some('/') => out.push('/'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(character);
        }
    }
    if source.flags.contains('i') { format!("(?i){out}") } else { out }
}

/// A compiled JavaScript pattern.
pub struct JsRegex(fancy_regex::Regex);

impl JsRegex {
    pub fn new(source: &RegexSource) -> Option<Self> {
        fancy_regex::Regex::new(&translate_pattern(source)).ok().map(Self)
    }

    pub fn test(&self, text: &str) -> bool {
        self.0.is_match(text).unwrap_or(false)
    }
}

/// The tool input schemas and the parser that runs them.
pub struct Validator {
    table: SchemaTable,
    regexes: HashMap<(usize, usize), JsRegex>,
    optin: Vec<OnceLock<Option<Opt>>>,
    optout: Vec<OnceLock<bool>>,
    /// Refinement ids the table names that have no Rust port: they pass.
    missing: Vec<String>,
}

const FORMAT_SLOT: usize = usize::MAX;

impl Validator {
    pub fn new(table: SchemaTable) -> Self {
        let mut regexes = HashMap::new();
        let mut missing = Vec::new();
        for (id, node) in table.nodes.iter().enumerate() {
            if let Some(pattern) = &node.pattern
                && let Some(regex) = JsRegex::new(pattern)
            {
                regexes.insert((id, FORMAT_SLOT), regex);
            }
            for (index, check) in node.checks.iter().enumerate() {
                if let Some(pattern) = &check.pattern
                    && let Some(regex) = JsRegex::new(pattern)
                {
                    regexes.insert((id, index), regex);
                }
                if let Some(function) = &check.function
                    && refinements::lookup(function).is_none()
                    && !missing.contains(function)
                {
                    missing.push(function.clone());
                }
            }
            if let Some(function) = &node.function
                && refinements::lookup(function).is_none()
                && !missing.contains(function)
            {
                missing.push(function.clone());
            }
        }
        let count = table.nodes.len();
        Self { table, regexes, optin: (0..count).map(|_| OnceLock::new()).collect(), optout: (0..count).map(|_| OnceLock::new()).collect(), missing }
    }

    /// Refinement and transform ids without a Rust port.
    pub fn missing_refinements(&self) -> &[String] {
        &self.missing
    }

    /// Whether `tool` names a tool schema. Roots named `schema:` are schemas a check parses a
    /// value against, not tools.
    pub fn has_tool(&self, tool: &str) -> bool {
        !tool.starts_with("schema:") && self.table.roots.contains_key(tool)
    }

    /// Whether `value` parses with the root schema `name` (`safeParse(...).success`), or its issues.
    pub fn safe_parse(&self, name: &str, value: &Value) -> Result<Value, Vec<Issue>> {
        match self.parse(name, value) {
            Some(result) => result,
            None => Err(vec![Issue::custom(format!("schema {name} is missing"), Vec::new())]),
        }
    }

    pub fn tool_names(&self) -> impl Iterator<Item = &String> {
        self.table.roots.keys().filter(|name| !name.starts_with("schema:"))
    }

    pub fn root(&self, tool: &str) -> Option<usize> {
        self.table.roots.get(tool).copied()
    }

    pub fn node(&self, id: usize) -> &Node {
        &self.table.nodes[id]
    }

    /// Parses `input` with the tool's schema: the parsed arguments, or the issues. When a check
    /// threw, as a JavaScript budget assert does, the only issue has the code [`THROWN`].
    pub fn parse(&self, tool: &str, input: &Value) -> Option<Result<Value, Vec<Issue>>> {
        let root = self.root(tool)?;
        let mut payload = Payload::of(Some(input.clone()));
        self.run(root, &mut payload, 0);
        if let Some(thrown) = payload.issues.iter().position(|issue| issue.code == THROWN) {
            return Some(Err(vec![payload.issues.swap_remove(thrown)]));
        }
        Some(if payload.issues.is_empty() { Ok(payload.value.unwrap_or(Value::Null)) } else { Err(payload.issues) })
    }

    fn shape_entries(&self, node: &Node) -> Vec<(String, usize)> {
        let shape = node.shape.as_ref();
        node.keys.iter().filter_map(|key| shape.and_then(|shape| shape.get(key)).and_then(Value::as_u64).map(|id| (key.clone(), id as usize))).collect()
    }

    fn optin(&self, id: usize, depth: usize) -> Option<Opt> {
        if depth > 64 {
            return None;
        }
        if let Some(value) = self.optin[id].get() {
            return *value;
        }
        let node = &self.table.nodes[id];
        let inner = |field: Option<usize>| field.and_then(|inner| self.optin(inner, depth + 1));
        let value = match node.kind.as_str() {
            "optional" | "catch" => Some(if inner(node.inner) == Some(Opt::Defaulted) { Opt::Defaulted } else { Opt::Optional }),
            "default" | "prefault" => Some(Opt::Defaulted),
            "nullable" | "readonly" | "lazy" => inner(node.inner),
            "pipe" => inner(node.input),
            "transform" => Some(Opt::Optional),
            "union" => {
                let options: Vec<Option<Opt>> = node.options.iter().map(|option| self.optin(*option, depth + 1)).collect();
                if options.contains(&Some(Opt::Defaulted)) {
                    Some(Opt::Defaulted)
                } else if options.iter().any(Option::is_some) {
                    Some(Opt::Optional)
                } else {
                    None
                }
            }
            _ => None,
        };
        let _ = self.optin[id].set(value);
        value
    }

    fn optout(&self, id: usize, depth: usize) -> bool {
        if depth > 64 {
            return false;
        }
        if let Some(value) = self.optout[id].get() {
            return *value;
        }
        let node = &self.table.nodes[id];
        let value = match node.kind.as_str() {
            "optional" => true,
            "nullable" | "readonly" | "lazy" | "catch" => node.inner.is_some_and(|inner| self.optout(inner, depth + 1)),
            "pipe" => node.output.is_some_and(|output| self.optout(output, depth + 1)),
            "union" => node.options.iter().any(|option| self.optout(*option, depth + 1)),
            _ => false,
        };
        let _ = self.optout[id].set(value);
        value
    }

    /// `_zod.values`: the values a schema accepts when it is a finite set. `None` in the set
    /// stands for `undefined`.
    fn values(&self, id: usize, depth: usize) -> Option<Vec<Option<Value>>> {
        if depth > 64 {
            return None;
        }
        let node = &self.table.nodes[id];
        match node.kind.as_str() {
            "enum" | "literal" => node.values.as_ref().map(|values| values.iter().cloned().map(Some).collect()),
            "optional" => self.values(node.inner?, depth + 1).map(|mut values| {
                values.push(None);
                values
            }),
            "nullable" => self.values(node.inner?, depth + 1).map(|mut values| {
                values.push(Some(Value::Null));
                values
            }),
            "default" | "prefault" | "readonly" | "catch" | "lazy" => self.values(node.inner?, depth + 1),
            "nonoptional" => self.values(node.inner?, depth + 1).map(|values| values.into_iter().filter(Option::is_some).collect()),
            "pipe" => self.values(node.input?, depth + 1),
            "union" => {
                let mut all = Vec::new();
                for option in &node.options {
                    all.extend(self.values(*option, depth + 1)?);
                }
                Some(all)
            }
            _ => None,
        }
    }

    /// `_zod.propValues[key]` of an object option of a discriminated union.
    fn prop_values(&self, id: usize, key: &str, depth: usize) -> Option<Vec<Option<Value>>> {
        if depth > 64 {
            return None;
        }
        let node = &self.table.nodes[id];
        match node.kind.as_str() {
            "object" => {
                let field = self.shape_entries(node).into_iter().find(|(name, _)| name == key)?.1;
                let mut values = self.values(field, 0)?;
                if self.optin(field, 0).is_some() && !values.contains(&None) {
                    values.push(None);
                }
                Some(values)
            }
            "pipe" => self.prop_values(node.input?, key, depth + 1),
            "lazy" | "readonly" => self.prop_values(node.inner?, key, depth + 1),
            "union" => {
                let mut all = Vec::new();
                for option in &node.options {
                    all.extend(self.prop_values(*option, key, depth + 1)?);
                }
                Some(all)
            }
            _ => None,
        }
    }

    /// `capSize`: an array above a size check fails it before any item is parsed, and no later
    /// check reads the value.
    fn refuse_oversized(&self, id: usize, node: &Node, payload: &mut Payload) -> bool {
        let Some(length) = payload.value.as_ref().and_then(Value::as_array).map(Vec::len) else { return false };
        let oversized = node.checks.iter().enumerate().find(|(_, check)| {
            let cap = match check.check.as_str() {
                "max_length" => check.maximum,
                "length_equals" => check.length,
                _ => None,
            };
            cap.is_some_and(|cap| length as f64 > cap)
        });
        let Some((slot, check)) = oversized else { return false };
        self.apply_check(id, node, slot, check, payload);
        if let Some(issue) = payload.issues.last_mut() {
            issue.proceed = Some(false);
        }
        true
    }

    fn run(&self, id: usize, payload: &mut Payload, depth: usize) {
        if depth > 256 {
            payload.issues.push(Issue::new("custom", "Invalid input".to_owned(), None));
            return;
        }
        let node = &self.table.nodes[id];
        self.parse_node(id, node, payload, depth);
        let format_check = matches!(node.kind.as_str(), "string" | "number") && node.format.is_some();
        let custom_check = node.kind == "custom";
        if node.checks.is_empty() && !format_check && !custom_check {
            return;
        }
        let mut is_aborted = aborted(payload, 0);
        let leading: Option<Check> = if format_check {
            Some(Check {
                check: if node.kind == "number" { "number_format".to_owned() } else { "string_format".to_owned() },
                format: node.format.clone(),
                pattern: node.pattern.clone(),
                ..empty_check()
            })
        } else if custom_check {
            Some(Check { check: "custom".to_owned(), function: node.function.clone(), message: node.message.clone(), ..empty_check() })
        } else {
            None
        };
        let all: Vec<(usize, &Check)> = leading.iter().map(|check| (FORMAT_SLOT, check)).chain(node.checks.iter().enumerate()).collect();
        for (slot, check) in all {
            let length_check = matches!(check.check.as_str(), "max_length" | "min_length" | "length_equals");
            if length_check {
                if explicitly_aborted(payload) {
                    continue;
                }
                if !payload.value.as_ref().is_some_and(|value| measured_length(value).is_some()) {
                    continue;
                }
            } else if is_aborted {
                continue;
            }
            let before = payload.issues.len();
            self.apply_check(id, node, slot, check, payload);
            if payload.issues.len() != before && !is_aborted {
                is_aborted = aborted(payload, before);
            }
        }
    }

    fn apply_check(&self, id: usize, node: &Node, slot: usize, check: &Check, payload: &mut Payload) {
        let own = check.message.as_deref().or(node.message.as_deref());
        let proceed = Some(!check.abort.unwrap_or(false));
        let Some(value) = payload.value.clone() else {
            if check.check == "custom" {
                self.apply_custom(check, own, proceed, payload);
            }
            return;
        };
        match check.check.as_str() {
            "max_length" | "min_length" | "length_equals" => {
                let Some((length, origin)) = measured_length(&value) else { return };
                let mut issue = match check.check.as_str() {
                    "max_length" => {
                        let maximum = check.maximum.unwrap_or(f64::INFINITY);
                        if length <= maximum {
                            return;
                        }
                        Issue::new("too_big", own.map(str::to_owned).unwrap_or_else(|| too_big_message(origin, maximum, true, false)), proceed)
                    }
                    "min_length" => {
                        let minimum = check.minimum.unwrap_or(0.0);
                        if length >= minimum {
                            return;
                        }
                        Issue::new("too_small", own.map(str::to_owned).unwrap_or_else(|| too_small_message(origin, minimum, true, false)), proceed)
                    }
                    _ => {
                        let expected = check.length.unwrap_or(0.0);
                        if length == expected {
                            return;
                        }
                        if length > expected {
                            Issue::new("too_big", own.map(str::to_owned).unwrap_or_else(|| too_big_message(origin, expected, true, true)), proceed)
                        } else {
                            Issue::new("too_small", own.map(str::to_owned).unwrap_or_else(|| too_small_message(origin, expected, true, true)), proceed)
                        }
                    }
                };
                issue.proceed = proceed;
                payload.issues.push(issue);
            }
            "less_than" | "greater_than" => {
                let Some(number) = value.as_f64() else { return };
                let bound = check.value.as_ref().and_then(Value::as_f64).unwrap_or(0.0);
                let inclusive = check.inclusive.unwrap_or(false);
                if check.check == "less_than" {
                    if if inclusive { number <= bound } else { number < bound } {
                        return;
                    }
                    payload.issues.push(Issue::new(
                        "too_big",
                        own.map(str::to_owned).unwrap_or_else(|| too_big_message("number", bound, inclusive, false)),
                        proceed,
                    ));
                } else {
                    if if inclusive { number >= bound } else { number > bound } {
                        return;
                    }
                    payload.issues.push(Issue::new(
                        "too_small",
                        own.map(str::to_owned).unwrap_or_else(|| too_small_message("number", bound, inclusive, false)),
                        proceed,
                    ));
                }
            }
            "multiple_of" => {
                let Some(number) = value.as_f64() else { return };
                let divisor = check.value.as_ref().and_then(Value::as_f64).unwrap_or(1.0);
                let ratio = number / divisor;
                let rounded = ratio.round();
                let tolerance = 4.0 * f64::EPSILON * ratio.abs().max(1.0);
                if (ratio - rounded).abs() < tolerance {
                    return;
                }
                let message = own.map(str::to_owned).unwrap_or_else(|| format!("Invalid number: must be a multiple of {}", js_number(divisor)));
                payload.issues.push(Issue::new("not_multiple_of", message, proceed));
            }
            "number_format" => {
                let Some(number) = value.as_f64() else { return };
                let format = check.format.as_deref().unwrap_or("float64");
                let integer = format.contains("int");
                let (minimum, maximum) = match format {
                    "safeint" => (-9_007_199_254_740_991.0, 9_007_199_254_740_991.0),
                    "int32" => (-2_147_483_648.0, 2_147_483_647.0),
                    "uint32" => (0.0, 4_294_967_295.0),
                    "float32" => (-3.402_823_466_385_288_6e38, 3.402_823_466_385_288_6e38),
                    _ => (-f64::MAX, f64::MAX),
                };
                if integer {
                    if number.fract() != 0.0 {
                        let mut issue = invalid_type("int", Some(&value), own);
                        issue.proceed = Some(false);
                        payload.issues.push(issue);
                        return;
                    }
                    if number.abs() > 9_007_199_254_740_991.0 {
                        let issue = if number > 0.0 {
                            Issue::new(
                                "too_big",
                                own.map(str::to_owned).unwrap_or_else(|| too_big_message("int", 9_007_199_254_740_991.0, true, false)),
                                proceed,
                            )
                        } else {
                            Issue::new(
                                "too_small",
                                own.map(str::to_owned).unwrap_or_else(|| too_small_message("int", -9_007_199_254_740_991.0, true, false)),
                                proceed,
                            )
                        };
                        payload.issues.push(issue);
                        return;
                    }
                }
                if number < minimum {
                    payload.issues.push(Issue::new(
                        "too_small",
                        own.map(str::to_owned).unwrap_or_else(|| too_small_message("number", minimum, true, false)),
                        proceed,
                    ));
                }
                if number > maximum {
                    payload.issues.push(Issue::new(
                        "too_big",
                        own.map(str::to_owned).unwrap_or_else(|| too_big_message("number", maximum, true, false)),
                        proceed,
                    ));
                }
            }
            "string_format" => {
                let Some(text) = value.as_str() else { return };
                let format = check.format.as_deref().unwrap_or("regex");
                let passes = match self.regexes.get(&(id, slot)) {
                    Some(regex) => regex.test(text),
                    None if check.pattern.is_some() => true,
                    None => format_passes(format, text),
                };
                if passes {
                    return;
                }
                let message = own.map(str::to_owned).unwrap_or_else(|| match format {
                    "regex" => {
                        format!("Invalid string: must match pattern {}", check.pattern.as_ref().map(|pattern| pattern.text.as_str()).unwrap_or_default())
                    }
                    "starts_with" => format!("Invalid string: must start with \"{}\"", check.prefix.clone().unwrap_or_default()),
                    "ends_with" => format!("Invalid string: must end with \"{}\"", check.suffix.clone().unwrap_or_default()),
                    "includes" => format!("Invalid string: must include \"{}\"", check.includes.clone().unwrap_or_default()),
                    other => format!("Invalid {}", format_name(other)),
                });
                payload.issues.push(Issue::new("invalid_format", message, proceed));
            }
            "overwrite" => {
                if let Some(Refinement::Overwrite(function)) = check.function.as_deref().and_then(refinements::lookup) {
                    payload.value = Some(function(value));
                }
            }
            "custom" => self.apply_custom(check, own, proceed, payload),
            _ => {}
        }
    }

    fn apply_custom(&self, check: &Check, own: Option<&str>, proceed: Option<bool>, payload: &mut Payload) {
        let Some(id) = check.function.as_deref() else { return };
        match refinements::lookup(id) {
            Some(Refinement::Refine(function)) => {
                if !function(payload.value.as_ref()) {
                    let path = check
                        .path
                        .as_ref()
                        .map(|path| {
                            path.iter()
                                .map(|segment| match segment {
                                    Value::Number(number) => PathSegment::Index(number.as_u64().unwrap_or(0) as usize),
                                    other => PathSegment::Key(other.as_str().map(str::to_owned).unwrap_or_else(|| other.to_string())),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut issue = Issue::custom(own.unwrap_or("Invalid input"), path);
                    issue.proceed = proceed;
                    payload.issues.push(issue);
                }
            }
            Some(refinement @ (Refinement::SuperRefine(_) | Refinement::SuperRefineNested(_))) => {
                let mut raised = Vec::new();
                let value = payload.value.as_ref().unwrap_or(&Value::Null);
                match refinement {
                    Refinement::SuperRefine(function) => function(value, &mut raised),
                    Refinement::SuperRefineNested(function) => function(value, &mut raised, self),
                    _ => {}
                }
                for mut issue in raised {
                    if issue.message.is_empty() {
                        issue.message = own.unwrap_or("Invalid input").to_owned();
                    }
                    payload.issues.push(issue);
                }
            }
            _ => {}
        }
    }

    fn parse_node(&self, id: usize, node: &Node, payload: &mut Payload, depth: usize) {
        let own = node.message.as_deref();
        match node.kind.as_str() {
            "string" => {
                if !matches!(payload.value, Some(Value::String(_))) {
                    payload.issues.push(invalid_type("string", payload.value.as_ref(), own));
                }
            }
            "number" => {
                if !matches!(payload.value, Some(Value::Number(_))) {
                    payload.issues.push(invalid_type("number", payload.value.as_ref(), own));
                }
            }
            "boolean" => {
                if !matches!(payload.value, Some(Value::Bool(_))) {
                    payload.issues.push(invalid_type("boolean", payload.value.as_ref(), own));
                }
            }
            "null" => {
                if !matches!(payload.value, Some(Value::Null)) {
                    payload.issues.push(invalid_type("null", payload.value.as_ref(), own));
                }
            }
            "undefined" | "void" => {
                if payload.value.is_some() {
                    payload.issues.push(invalid_type(&node.kind, payload.value.as_ref(), own));
                }
            }
            "never" => payload.issues.push(invalid_type("never", payload.value.as_ref(), own)),
            "unknown" | "any" | "custom" => {}
            "enum" | "literal" => {
                let values = node.values.clone().unwrap_or_default();
                let found = payload.value.as_ref().is_some_and(|value| values.iter().any(|candidate| js_equal(candidate, value)));
                if !found {
                    payload.issues.push(invalid_value(&values, own));
                }
            }
            "object" => self.parse_object(node, payload, own, depth),
            "array" => {
                if !self.refuse_oversized(id, node, payload) {
                    self.parse_array(node, payload, own, depth);
                }
            }
            "tuple" => self.parse_tuple(node, payload, own, depth),
            "record" => self.parse_record(node, payload, own, depth),
            "union" => self.parse_union(node, payload, own, depth),
            "optional" => {
                let inner = node.inner.unwrap_or(id);
                if payload.value.is_none() {
                    if self.optin(inner, 0) != Some(Opt::Defaulted) {
                        return;
                    }
                    let mut result = Payload::of(None);
                    self.run(inner, &mut result, depth + 1);
                    payload.value = if result.issues.is_empty() { result.value } else { None };
                    return;
                }
                self.run(inner, payload, depth + 1);
            }
            "nullable" => {
                if payload.value == Some(Value::Null) {
                    return;
                }
                self.run(node.inner.unwrap_or(id), payload, depth + 1);
            }
            "default" => {
                if payload.value.is_none() {
                    payload.value = if node.default_undefined { None } else { node.default.clone() };
                    return;
                }
                self.run(node.inner.unwrap_or(id), payload, depth + 1);
                if payload.value.is_none() {
                    payload.value = if node.default_undefined { None } else { node.default.clone() };
                }
            }
            "prefault" => {
                if payload.value.is_none() && !node.default_undefined {
                    payload.value = node.default.clone();
                }
                self.run(node.inner.unwrap_or(id), payload, depth + 1);
            }
            "readonly" | "lazy" => self.run(node.inner.unwrap_or(id), payload, depth + 1),
            "nonoptional" => {
                self.run(node.inner.unwrap_or(id), payload, depth + 1);
                if payload.issues.is_empty() && payload.value.is_none() {
                    payload.issues.push(invalid_type("nonoptional", None, own));
                }
            }
            "catch" => {
                let mut result = Payload::of(payload.value.clone());
                self.run(node.inner.unwrap_or(id), &mut result, depth + 1);
                if result.issues.is_empty() {
                    payload.value = result.value;
                } else if let Some(Refinement::Transform(function)) = node.function.as_deref().and_then(refinements::lookup) {
                    payload.value = function(payload.value.take().unwrap_or(Value::Null)).ok();
                }
            }
            "pipe" => {
                self.run(node.input.unwrap_or(id), payload, depth + 1);
                if payload.issues.iter().any(|issue| issue.code != "unrecognized_keys") {
                    payload.aborted = true;
                    return;
                }
                self.run(node.output.unwrap_or(id), payload, depth + 1);
            }
            "transform" => match node.function.as_deref().and_then(refinements::lookup) {
                Some(Refinement::Transform(function)) => match function(payload.value.take().unwrap_or(Value::Null)) {
                    Ok(value) => payload.value = Some(value),
                    Err(message) => {
                        payload.issues.push(Issue::custom(message, Vec::new()));
                    }
                },
                Some(Refinement::Assert(function)) => {
                    if let Err(message) = function(payload.value.as_ref().unwrap_or(&Value::Null)) {
                        payload.issues.push(Issue::new(THROWN, message, Some(false)));
                        payload.aborted = true;
                    }
                }
                _ => {}
            },
            other => {
                payload.issues.push(Issue::new("custom", format!("Unsupported schema type {other}"), None));
            }
        }
    }

    fn handle_property(&self, result: Payload, out: &mut Map<String, Value>, issues: &mut Vec<Issue>, key: &str, present: bool, field: usize) {
        let optin = self.optin(field, 0);
        let optout = self.optout(field, 0);
        if !present && optout && optin == Some(Opt::Optional) {
            return;
        }
        if !result.issues.is_empty() {
            if optin.is_some() && optout && !present {
                return;
            }
            issues.extend(prefix(PathSegment::Key(key.to_owned()), result.issues.clone()));
        }
        if !present && optin.is_none() {
            if result.issues.is_empty() {
                let mut issue = invalid_type("nonoptional", None, None);
                issue.path = vec![PathSegment::Key(key.to_owned())];
                issues.push(issue);
            }
            return;
        }
        if let Some(value) = result.value {
            out.insert(key.to_owned(), value);
        }
    }

    fn parse_object(&self, node: &Node, payload: &mut Payload, own: Option<&str>, depth: usize) {
        let Some(Value::Object(input)) = payload.value.clone() else {
            payload.issues.push(invalid_type("object", payload.value.as_ref(), own));
            return;
        };
        let mut out = Map::new();
        let mut issues = std::mem::take(&mut payload.issues);
        let entries = self.shape_entries(node);
        for (key, field) in &entries {
            if key == "__proto__" {
                continue;
            }
            let mut result = Payload::of(input.get(key).cloned());
            self.run(*field, &mut result, depth + 1);
            self.handle_property(result, &mut out, &mut issues, key, input.contains_key(key), *field);
        }
        if let Some(catchall) = node.catchall {
            let known: Vec<&String> = entries.iter().map(|(key, _)| key).collect();
            let never = self.table.nodes[catchall].kind == "never";
            let mut unrecognized = Vec::new();
            for key in js_keys(&input) {
                if known.contains(&&key) {
                    continue;
                }
                if key == "__proto__" || never {
                    if never {
                        unrecognized.push(key);
                    }
                    continue;
                }
                let mut result = Payload::of(input.get(&key).cloned());
                self.run(catchall, &mut result, depth + 1);
                self.handle_property(result, &mut out, &mut issues, &key, true, catchall);
            }
            if !unrecognized.is_empty() {
                let plural = if unrecognized.len() > 1 { "s" } else { "" };
                let message = own.map(str::to_owned).unwrap_or_else(|| {
                    format!("Unrecognized key{plural}: {}", unrecognized.iter().map(|key| format!("\"{key}\"")).collect::<Vec<_>>().join(", "))
                });
                issues.push(Issue { keys: unrecognized, ..Issue::new("unrecognized_keys", message, Some(true)) });
            }
        }
        payload.issues = issues;
        payload.value = Some(Value::Object(out));
    }

    fn parse_array(&self, node: &Node, payload: &mut Payload, own: Option<&str>, depth: usize) {
        let Some(Value::Array(input)) = payload.value.clone() else {
            payload.issues.push(invalid_type("array", payload.value.as_ref(), own));
            return;
        };
        let Some(element) = node.element else { return };
        let mut out = Vec::with_capacity(input.len());
        for (index, item) in input.into_iter().enumerate() {
            let mut result = Payload::of(Some(item));
            self.run(element, &mut result, depth + 1);
            payload.issues.extend(prefix(PathSegment::Index(index), result.issues));
            out.push(result.value.unwrap_or(Value::Null));
        }
        payload.value = Some(Value::Array(out));
    }

    fn parse_tuple(&self, node: &Node, payload: &mut Payload, own: Option<&str>, depth: usize) {
        let Some(Value::Array(input)) = payload.value.clone() else {
            payload.issues.push(invalid_type("tuple", payload.value.as_ref(), own));
            return;
        };
        let items = &node.items;
        let start = |optin: bool| {
            for index in (0..items.len()).rev() {
                let omittable = if optin { self.optin(items[index], 0).is_some() } else { self.optout(items[index], 0) };
                if !omittable {
                    return index + 1;
                }
            }
            0
        };
        let optin_start = start(true);
        let optout_start = start(false);
        if node.rest.is_none() {
            if input.len() < optin_start {
                payload.issues.push(Issue::new(
                    "too_small",
                    own.map(str::to_owned).unwrap_or_else(|| too_small_message("array", optin_start as f64, true, false)),
                    None,
                ));
                return;
            }
            if input.len() > items.len() {
                payload.issues.push(Issue::new(
                    "too_big",
                    own.map(str::to_owned).unwrap_or_else(|| too_big_message("array", items.len() as f64, true, false)),
                    None,
                ));
            }
        }
        let results: Vec<Payload> = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let mut result = Payload::of(input.get(index).cloned());
                self.run(*item, &mut result, depth + 1);
                result
            })
            .collect();
        let mut out: Vec<Option<Value>> = Vec::new();
        if let Some(rest) = node.rest {
            for (offset, element) in input.iter().skip(items.len()).enumerate() {
                let index = items.len() + offset;
                let mut result = Payload::of(Some(element.clone()));
                self.run(rest, &mut result, depth + 1);
                payload.issues.extend(prefix(PathSegment::Index(index), result.issues));
                if out.len() <= index {
                    out.resize(index + 1, None);
                }
                out[index] = result.value;
            }
        }
        let mut fixed: Vec<Option<Value>> = Vec::new();
        for (index, result) in results.into_iter().enumerate() {
            let present = index < input.len();
            if !present && index >= optout_start && self.optin(items[index], 0) == Some(Opt::Optional) {
                break;
            }
            if !result.issues.is_empty() {
                if !present && index >= optout_start {
                    break;
                }
                payload.issues.extend(prefix(PathSegment::Index(index), result.issues));
            }
            fixed.push(result.value);
        }
        while fixed.len() > input.len() && fixed.last().is_some_and(Option::is_none) && self.optout(items[fixed.len() - 1], 0) {
            fixed.pop();
        }
        let mut all: Vec<Value> = fixed.into_iter().map(|value| value.unwrap_or(Value::Null)).collect();
        for value in out.into_iter().skip(all.len()) {
            all.push(value.unwrap_or(Value::Null));
        }
        payload.value = Some(Value::Array(all));
    }

    fn parse_record(&self, node: &Node, payload: &mut Payload, own: Option<&str>, depth: usize) {
        let Some(Value::Object(input)) = payload.value.clone() else {
            payload.issues.push(invalid_type("record", payload.value.as_ref(), own));
            return;
        };
        let (Some(key_type), Some(value_type)) = (node.key_type, node.value_type) else { return };
        let loose = node.mode.as_deref() == Some("loose");
        let mut out = Map::new();
        let mut unrecognized: Vec<String> = Vec::new();
        let enumerable = self.values(key_type, 0);
        if let Some(values) = enumerable.as_ref().filter(|_| node.mode.as_deref() != Some("partial")) {
            let mut record_keys = Vec::new();
            for key in values.iter().flatten() {
                let key_text = match key {
                    Value::String(text) => text.clone(),
                    Value::Number(number) => js_number(number.as_f64().unwrap_or(0.0)),
                    _ => continue,
                };
                record_keys.push(key_text.clone());
                if key_text == "__proto__" {
                    continue;
                }
                let mut result = Payload::of(input.get(&key_text).cloned());
                self.run(value_type, &mut result, depth + 1);
                payload.issues.extend(prefix(PathSegment::Key(key_text.clone()), result.issues));
                if let Some(value) = result.value {
                    out.insert(key_text, value);
                }
            }
            for key in js_keys(&input) {
                if !record_keys.contains(&key) {
                    if loose {
                        if let Some(value) = input.get(&key) {
                            out.insert(key, value.clone());
                        }
                    } else {
                        unrecognized.push(key);
                    }
                }
            }
        } else {
            for key in js_keys(&input) {
                if key == "__proto__" {
                    continue;
                }
                let mut key_result = Payload::of(Some(Value::String(key.clone())));
                self.run(key_type, &mut key_result, depth + 1);
                if !key_result.issues.is_empty() && is_numeric_text(&key) {
                    let mut retry = Payload::of(key.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map(Value::Number));
                    self.run(key_type, &mut retry, depth + 1);
                    if retry.issues.is_empty() {
                        key_result = retry;
                    }
                }
                if !key_result.issues.is_empty() {
                    if loose {
                        if let Some(value) = input.get(&key) {
                            out.insert(key, value.clone());
                        }
                    } else if enumerable.is_some() {
                        unrecognized.push(key);
                    } else {
                        let mut issue = Issue::new("invalid_key", own.map(str::to_owned).unwrap_or_else(|| "Invalid key in record".to_owned()), None);
                        issue.path = vec![PathSegment::Key(key)];
                        payload.issues.push(issue);
                    }
                    continue;
                }
                let out_key = match key_result.value {
                    Some(Value::String(text)) => text,
                    Some(other) => other.to_string(),
                    None => key.clone(),
                };
                let mut result = Payload::of(input.get(&key).cloned());
                self.run(value_type, &mut result, depth + 1);
                payload.issues.extend(prefix(PathSegment::Key(key.clone()), result.issues));
                if let Some(value) = result.value {
                    out.insert(out_key, value);
                }
            }
        }
        if !unrecognized.is_empty() {
            let plural = if unrecognized.len() > 1 { "s" } else { "" };
            let message = own
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Unrecognized key{plural}: {}", unrecognized.iter().map(|key| format!("\"{key}\"")).collect::<Vec<_>>().join(", ")));
            payload.issues.push(Issue { keys: unrecognized, ..Issue::new("unrecognized_keys", message, Some(true)) });
        }
        payload.value = Some(Value::Object(out));
    }

    fn parse_union(&self, node: &Node, payload: &mut Payload, own: Option<&str>, depth: usize) {
        if let Some(discriminator) = &node.discriminator {
            let Some(Value::Object(input)) = payload.value.as_ref() else {
                payload.issues.push(invalid_type("object", payload.value.as_ref(), own));
                return;
            };
            let value = input.get(discriminator).cloned();
            // The discriminator map: each value to the one option that claims it; a value two
            // options claim maps to none.
            let mut map: Vec<(Option<Value>, Option<usize>)> = Vec::new();
            for option in &node.options {
                for candidate in self.prop_values(*option, discriminator, 0).unwrap_or_default() {
                    match map.iter_mut().find(|(known, _)| option_equal(known, &candidate)) {
                        Some(entry) => entry.1 = None,
                        None => map.push((candidate, Some(*option))),
                    }
                }
            }
            if let Some((_, Some(option))) = map.iter().find(|(known, _)| option_equal(known, &value)) {
                self.run(*option, payload, depth + 1);
                return;
            }
            if node.union_fallback == Some(true) {
                self.parse_plain_union(node, payload, own, depth);
                return;
            }
            let options: Vec<String> = map
                .iter()
                .filter(|(_, option)| option.is_some())
                .map(|(value, _)| match value {
                    None => "undefined".to_owned(),
                    Some(Value::String(text)) => text.clone(),
                    Some(other) => stringify_primitive(other),
                })
                .collect();
            let message = own.map(str::to_owned).unwrap_or_else(|| {
                if options.is_empty() {
                    "Invalid input".to_owned()
                } else {
                    format!("Invalid discriminator value. Expected {}", options.iter().map(|option| format!("'{option}'")).collect::<Vec<_>>().join(" | "))
                }
            });
            let mut issue = Issue::new("invalid_union", message, None);
            issue.path = vec![PathSegment::Key(discriminator.clone())];
            payload.issues.push(issue);
            return;
        }
        self.parse_plain_union(node, payload, own, depth);
    }

    fn parse_plain_union(&self, node: &Node, payload: &mut Payload, own: Option<&str>, depth: usize) {
        if node.options.len() == 1 {
            self.run(node.options[0], payload, depth + 1);
            return;
        }
        let mut results = Vec::new();
        for option in &node.options {
            let mut result = Payload::of(payload.value.clone());
            self.run(*option, &mut result, depth + 1);
            if result.issues.is_empty() {
                payload.value = result.value;
                return;
            }
            if result.issues.iter().any(|issue| issue.code == THROWN) {
                payload.issues.extend(result.issues);
                payload.aborted = true;
                return;
            }
            results.push(result);
        }
        let nonaborted: Vec<usize> = results.iter().enumerate().filter(|(_, result)| !aborted(result, 0)).map(|(index, _)| index).collect();
        if nonaborted.len() == 1 {
            let chosen = results.swap_remove(nonaborted[0]);
            payload.value = chosen.value;
            payload.issues = chosen.issues;
            payload.aborted = chosen.aborted;
            return;
        }
        let message = own.map(str::to_owned).unwrap_or_else(|| "Invalid input".to_owned());
        let errors = results.into_iter().map(|result| result.issues).collect();
        payload.issues.push(Issue { errors, ..Issue::new("invalid_union", message, None) });
    }
}

fn empty_check() -> Check {
    Check {
        check: String::new(),
        minimum: None,
        maximum: None,
        length: None,
        inclusive: None,
        format: None,
        value: None,
        pattern: None,
        message: None,
        abort: None,
        function: None,
        path: None,
        prefix: None,
        suffix: None,
        includes: None,
    }
}

fn prefix(segment: PathSegment, issues: Vec<Issue>) -> Vec<Issue> {
    issues
        .into_iter()
        .map(|mut issue| {
            issue.path.insert(0, segment.clone());
            issue
        })
        .collect()
}

fn is_numeric_text(text: &str) -> bool {
    !text.is_empty() && text.parse::<f64>().is_ok_and(f64::is_finite) && !text.contains(char::is_whitespace)
}

/// JavaScript's `===` between two JSON values: numbers by value, objects and arrays never.
fn js_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Null, Value::Null) => true,
        _ => false,
    }
}

fn option_equal(left: &Option<Value>, right: &Option<Value>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => js_equal(a, b),
        _ => false,
    }
}

fn format_name(format: &str) -> &str {
    match format {
        "email" => "email address",
        "url" => "URL",
        "uuid" => "UUID",
        "datetime" => "ISO datetime",
        "date" => "ISO date",
        "time" => "ISO time",
        "ipv4" => "IPv4 address",
        "ipv6" => "IPv6 address",
        "regex" | "template_literal" => "input",
        other => other,
    }
}

/// String formats that carry no pattern in the table.
fn format_passes(format: &str, text: &str) -> bool {
    match format {
        "url" => url::Url::parse(text).is_ok_and(|url| url.has_host() || text.contains(':')),
        "ipv4" => text.parse::<std::net::Ipv4Addr>().is_ok(),
        "ipv6" => text.parse::<std::net::Ipv6Addr>().is_ok(),
        _ => true,
    }
}

/// The number of UTF-16 units of a string, as JavaScript's `length` counts them.
pub fn js_length(text: &str) -> usize {
    utf16_length(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_numbers_and_keys_as_javascript_does() {
        assert_eq!(js_number(9_007_199_254_740_991.0), "9007199254740991");
        assert_eq!(js_number(1.5), "1.5");
        assert_eq!(js_number(-1.0), "-1");
        let object: Map<String, Value> = serde_json::from_str(r#"{"b":1,"2":1,"a":1,"1":1}"#).unwrap();
        assert_eq!(js_keys(&object), vec!["1", "2", "b", "a"]);
    }

    #[test]
    fn translates_javascript_patterns() {
        let pattern = RegexSource { source: r"^\d+\/x$".into(), flags: "u".into(), text: String::new() };
        let regex = JsRegex::new(&pattern).unwrap();
        assert!(regex.test("12/x"));
        assert!(!regex.test("١٢/x"));
        let insensitive = JsRegex::new(&RegexSource { source: r"\.png$".into(), flags: "iu".into(), text: String::new() }).unwrap();
        assert!(insensitive.test("A.PNG"));
    }
}
