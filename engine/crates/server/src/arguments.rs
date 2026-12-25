//! Tool arguments: the shorthands agents send, and the invalid-arguments error that names each
//! wrong field and a working call.
//!
//! Ported from `src/hoi4_agent_tools/schemas/lenient-arguments.ts` (`normalizeToolArguments` and
//! its helpers) and `src/hoi4_agent_tools/mcp/server/argument-errors.ts` (`acceptedFields`,
//! `describeIssue`, `invalidArgumentsError`), commit b55a8aad. The examples are read from the
//! surface fixture, which the export script takes from `ARGUMENT_EXAMPLES`.

use serde_json::{Map, Value, json};

use crate::shaping::ToolError;
use crate::zod::{Issue, PathSegment, Validator, js_keys};

type Object = Map<String, Value>;

fn is_event_id(text: &str) -> bool {
    let Some((head, tail)) = text.rsplit_once('.') else { return false };
    !head.is_empty()
        && head.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        && !tail.is_empty()
        && tail.bytes().all(|byte| byte.is_ascii_digit())
}

/// `chaosx.nr14.*`, `chaosx.nr14.` and `chaosx.nr14*` all name the namespace `chaosx.nr14`.
fn without_wildcard(value: &str) -> String {
    let trimmed = value.trim_end_matches('*');
    if trimmed.len() != value.len() {
        return trimmed.strip_suffix('.').unwrap_or(trimmed).to_owned();
    }
    value.strip_suffix('.').unwrap_or(value).to_owned()
}

fn ends_with_txt(text: &str) -> bool {
    text.to_lowercase().ends_with(".txt")
}

/// Builds an object from entries, dropping `undefined` ones, as `Object.fromEntries(...filter)`.
fn object_of(entries: Vec<(String, Option<Value>)>) -> Value {
    let mut object = Object::new();
    for (key, value) in entries {
        if let Some(value) = value {
            object.insert(key, value);
        } else {
            object.shift_remove(&key);
        }
    }
    Value::Object(object)
}

fn with_kind_field(value: &Object) -> Value {
    let kind = value.get("kind");
    let target = match kind.and_then(Value::as_str) {
        Some("event") => "eventId",
        Some("namespace") => "namespace",
        Some("file" | "source") => "sourcePath",
        Some("node") => "nodeId",
        _ => return Value::Object(value.clone()),
    };
    let id = value.get("id");
    let path = value.get("path");
    let rest: Vec<(String, Value)> =
        value.iter().filter(|(key, _)| !matches!(key.as_str(), "kind" | "id" | "path")).map(|(k, v)| (k.clone(), v.clone())).collect();
    if rest.iter().any(|(key, _)| key == target) {
        return Value::Object(value.clone());
    }
    let given = if target == "sourcePath" { path.or(id) } else { id.or(path) };
    let Some(Value::String(given)) = given else { return Value::Object(value.clone()) };
    let target_value = if kind.and_then(Value::as_str) == Some("namespace") { without_wildcard(given) } else { given.clone() };
    let mut entries: Vec<(String, Option<Value>)> = vec![("kind".to_owned(), kind.cloned()), (target.to_owned(), Some(Value::String(target_value)))];
    entries.extend(rest.into_iter().map(|(key, value)| (key, Some(value))));
    if target == "sourcePath" {
        if path.is_some() {
            entries.push(("id".to_owned(), id.cloned()));
        }
    } else {
        entries.push(("path".to_owned(), path.cloned()));
    }
    object_of(entries)
}

/// An event selector as a string or an object without `kind`.
pub fn normalize_event_selector(value: &Value) -> Value {
    match value {
        Value::String(text) => {
            let trimmed = crate::refinements::js_trim(text);
            if is_event_id(trimmed) {
                json!({ "kind": "event", "eventId": trimmed })
            } else if ends_with_txt(trimmed) || trimmed.contains('/') {
                json!({ "kind": "file", "sourcePath": trimmed })
            } else {
                json!({ "kind": "namespace", "namespace": without_wildcard(trimmed) })
            }
        }
        Value::Object(object) if object.contains_key("kind") => with_kind_field(object),
        Value::Object(object) => {
            let only = |allowed: &[&str]| object.keys().all(|key| allowed.contains(&key.as_str()));
            if let Some(Value::String(event)) = object.get("eventId")
                && only(&["eventId"])
            {
                return json!({ "kind": "event", "eventId": event });
            }
            if let Some(Value::String(id)) = object.get("id")
                && only(&["id"])
            {
                return if is_event_id(id) {
                    json!({ "kind": "event", "eventId": id })
                } else {
                    json!({ "kind": "namespace", "namespace": without_wildcard(id) })
                };
            }
            if let Some(Value::String(namespace)) = object.get("namespace")
                && only(&["namespace"])
            {
                return json!({ "kind": "namespace", "namespace": without_wildcard(namespace) });
            }
            let source_path = object.get("sourcePath").and_then(Value::as_str).or_else(|| object.get("path").and_then(Value::as_str));
            if let Some(source_path) = source_path
                && only(&["sourcePath", "path", "line", "column"])
            {
                if let Some(line @ Value::Number(_)) = object.get("line") {
                    let mut out = json!({ "kind": "source", "sourcePath": source_path, "line": line });
                    if let Some(column @ Value::Number(_)) = object.get("column") {
                        out["column"] = column.clone();
                    }
                    return out;
                }
                return json!({ "kind": "file", "sourcePath": source_path });
            }
            if let Some(Value::String(node)) = object.get("nodeId")
                && only(&["nodeId"])
            {
                return json!({ "kind": "node", "nodeId": node });
            }
            value.clone()
        }
        other => other.clone(),
    }
}

fn clamp_limits(args: &mut Object, maximums: &[(&str, f64)]) {
    for (key, maximum) in maximums {
        if let Some(value) = args.get(*key).and_then(Value::as_f64)
            && value.is_finite()
            && value > *maximum
        {
            args.insert((*key).to_owned(), json!(*maximum as i64));
        }
    }
}

fn with_scenario_id(scenario: &Value, fallback: &str) -> Value {
    let Value::Object(object) = scenario else { return scenario.clone() };
    if object.contains_key("id") {
        return scenario.clone();
    }
    let name = object.get("name").and_then(Value::as_str).filter(|name| !name.is_empty());
    let label = object.get("label").and_then(Value::as_str).filter(|label| !label.is_empty());
    let id = name.or(label).unwrap_or(fallback);
    let mut out = Object::new();
    out.insert("id".to_owned(), Value::String(id.to_owned()));
    for (key, value) in object {
        if key != "name" {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

fn normalize_condition_scenario(value: &Value, index: usize) -> Value {
    let mut scenario = with_scenario_id(value, &format!("scenario-{}", index + 1));
    if let Value::Object(object) = &mut scenario
        && !object.contains_key("state")
    {
        object.insert("state".to_owned(), json!({}));
    }
    scenario
}

fn normalize_scenario_set(value: &Value) -> Value {
    let set = if value.is_array() { json!({ "scenarios": value }) } else { value.clone() };
    let Value::Object(object) = &set else { return set };
    let Some(Value::Array(scenarios)) = object.get("scenarios") else { return set };
    let mut out = object.clone();
    if !object.contains_key("id") {
        out.insert("id".to_owned(), json!("scenarios"));
    }
    out.insert(
        "scenarios".to_owned(),
        Value::Array(scenarios.iter().enumerate().map(|(index, scenario)| normalize_condition_scenario(scenario, index)).collect()),
    );
    Value::Object(out)
}

fn normalize_event_arguments(args: &Object) -> Object {
    let mut result = args.clone();
    if !result.contains_key("selector") {
        for key in ["eventId", "id", "namespace", "event"] {
            if let Some(value @ Value::String(_)) = result.get(key).cloned() {
                result.insert("selector".to_owned(), value);
                result.shift_remove(key);
                break;
            }
        }
    }
    if !result.contains_key("selector")
        && !result.contains_key("to")
        && result.contains_key("from")
        && result.get("mode").and_then(Value::as_str) != Some("explain_path")
        && let Some(from) = result.shift_remove("from")
    {
        result.insert("selector".to_owned(), from);
    }
    for key in ["selector", "from", "to"] {
        if let Some(value) = result.get(key).cloned() {
            result.insert(key.to_owned(), normalize_event_selector(&value));
        }
    }
    result
}

fn normalize_script_validate_arguments(args: &Object) -> Object {
    let mut result = args.clone();
    clamp_limits(&mut result, &[("limit", 32.0)]);
    for alias in ["file", "filePath", "sourcePath"] {
        if !result.contains_key("path")
            && let Some(value @ Value::String(_)) = result.get(alias).cloned()
        {
            result.insert("path".to_owned(), value);
            result.shift_remove(alias);
        }
    }
    for alias in ["snippet", "code", "text", "script", "body"] {
        if !result.contains_key("source")
            && let Some(value @ Value::String(_)) = result.get(alias).cloned()
        {
            result.insert("source".to_owned(), value);
            result.shift_remove(alias);
        }
    }
    if result.get("path").is_some_and(Value::is_string) && !result.contains_key("source") {
        result.shift_remove("kind");
        result.shift_remove("scope");
        if result.get("bindings").and_then(Value::as_array).is_some_and(Vec::is_empty) {
            result.shift_remove("bindings");
        }
    }
    if result.get("source").is_some_and(Value::is_string) && !result.contains_key("path") && !result.contains_key("scope") {
        result.insert("scope".to_owned(), json!("country"));
    }
    result
}

fn normalize_gui_arguments(args: &Object, default_scenario: bool) -> Object {
    let mut result = args.clone();
    let fallback = result.get("windowName").and_then(Value::as_str).unwrap_or("default").to_owned();
    if let Some(scenario) = result.get("scenario").cloned() {
        result.insert("scenario".to_owned(), with_scenario_id(&scenario, &fallback));
    } else if default_scenario || result.get("windowName").is_some_and(Value::is_string) {
        result.insert("scenario".to_owned(), json!({ "id": fallback }));
    }
    if let Some(Value::Array(related)) = result.get("relatedScenarios").cloned() {
        let normalized = related.iter().enumerate().map(|(index, scenario)| with_scenario_id(scenario, &format!("{fallback}-{}", index + 1))).collect();
        result.insert("relatedScenarios".to_owned(), Value::Array(normalized));
    }
    if let Some(Value::Object(generated)) = result.get("generatedScenarios").cloned() {
        let mut rest = generated.clone();
        let max = rest.shift_remove("maxScenarios");
        if let Some(max @ Value::Number(_)) = max
            && !rest.contains_key("count")
        {
            rest.insert("count".to_owned(), max);
            result.insert("generatedScenarios".to_owned(), Value::Object(rest));
        }
    }
    result
}

fn normalize_decision_arguments(args: &Object) -> Object {
    let mut result = args.clone();
    for alias in ["decisionId", "decision", "missionId"] {
        if !result.contains_key("id")
            && let Some(value @ Value::String(_)) = result.get(alias).cloned()
        {
            result.insert("id".to_owned(), value);
            result.shift_remove(alias);
        }
    }
    if !result.contains_key("mode") && result.get("id").is_some_and(Value::is_string) {
        result.insert("mode".to_owned(), json!("inspect"));
    }
    if let Some(Value::Array(scenarios)) = result.get("scenarios").cloned() {
        result.insert(
            "scenarios".to_owned(),
            Value::Array(scenarios.iter().enumerate().map(|(index, scenario)| normalize_condition_scenario(scenario, index)).collect()),
        );
    }
    let mode = result.get("mode").cloned().unwrap_or(json!("inventory"));
    let scenarios_empty = match result.get("scenarios") {
        None => true,
        Some(Value::Array(items)) => items.is_empty(),
        Some(_) => false,
    };
    if (mode == json!("inspect") || mode == json!("compare")) && scenarios_empty {
        let actor = result.get("actor").and_then(Value::as_str).map(str::to_owned);
        let mut scenario = json!({ "id": "no-facts", "state": {} });
        if let Some(actor) = &actor {
            scenario["actor"] = json!(actor);
        }
        result.insert("scenarios".to_owned(), json!([scenario]));
        if actor.is_some() {
            result.shift_remove("actor");
        }
    }
    result
}

fn normalize_probability_arguments(args: &Object) -> Object {
    let mut result = args.clone();
    if let Some(set) = result.get("scenarioSet").cloned() {
        result.insert("scenarioSet".to_owned(), normalize_scenario_set(&set));
    }
    if let Some(Value::String(source)) = result.get("source").cloned() {
        let value = if ends_with_txt(&source) { json!({ "path": source }) } else { json!({ "identifier": source }) };
        result.insert("source".to_owned(), value);
    }
    if let Some(pool @ Value::String(_)) = result.get("candidatePool").cloned() {
        result.insert("candidatePool".to_owned(), json!([pool]));
    }
    if let Some(Value::String(path)) = result.get("path").cloned()
        && !result.contains_key("source")
    {
        result.shift_remove("path");
        result.insert("source".to_owned(), json!({ "path": path }));
    }
    result
}

/// Rewrites the known shorthands of one tool; other tools and non-object arguments pass.
pub fn normalize_tool_arguments(name: &str, args: &Value) -> Value {
    let Value::Object(object) = args else { return args.clone() };
    let result = match name {
        "hoi4.event_inspect" => {
            let mut result = normalize_event_arguments(object);
            clamp_limits(&mut result, &[("maxDepth", 64.0), ("maxNodes", 5_000.0), ("maxEdges", 20_000.0)]);
            result
        }
        "hoi4.event_render" => {
            let mut result = normalize_event_arguments(object);
            clamp_limits(&mut result, &[("maxDepth", 64.0), ("maxNodes", 240.0)]);
            result
        }
        "hoi4.gui_inspect" => normalize_gui_arguments(object, false),
        "hoi4.gui_render" | "hoi4.gui_rewrite" => normalize_gui_arguments(object, true),
        "hoi4.decision_inspect" => normalize_decision_arguments(object),
        "hoi4.script_validate" => normalize_script_validate_arguments(object),
        "hoi4.probability_inspect" | "hoi4.probability_analyze" => normalize_probability_arguments(object),
        _ => return args.clone(),
    };
    Value::Object(result)
}

/// The fields the object at `path` accepts, so an unknown field names the expected shape.
pub fn accepted_fields(validator: &Validator, id: usize, path: &[PathSegment], depth: usize) -> Vec<String> {
    if depth > 32 {
        return Vec::new();
    }
    let node = validator.node(id);
    match node.kind.as_str() {
        "optional" | "nullable" | "default" | "prefault" | "readonly" | "catch" | "nonoptional" => {
            node.inner.map(|inner| accepted_fields(validator, inner, path, depth + 1)).unwrap_or_default()
        }
        "pipe" => {
            let from_input = node.input.map(|input| accepted_fields(validator, input, path, depth + 1)).unwrap_or_default();
            if from_input.is_empty() { node.output.map(|output| accepted_fields(validator, output, path, depth + 1)).unwrap_or_default() } else { from_input }
        }
        "union" => {
            let mut fields: Vec<String> = Vec::new();
            for option in &node.options {
                for field in accepted_fields(validator, *option, path, depth + 1) {
                    if !fields.contains(&field) {
                        fields.push(field);
                    }
                }
            }
            fields
        }
        "array" => match path.first() {
            Some(PathSegment::Index(_)) => node.element.map(|element| accepted_fields(validator, element, &path[1..], depth + 1)).unwrap_or_default(),
            _ => Vec::new(),
        },
        "record" => {
            if path.is_empty() {
                Vec::new()
            } else {
                node.value_type.map(|value| accepted_fields(validator, value, &path[1..], depth + 1)).unwrap_or_default()
            }
        }
        "object" => {
            let Some(first) = path.first() else { return node.keys.clone() };
            let key = first.text();
            node.shape
                .as_ref()
                .and_then(|shape| shape.get(&key))
                .and_then(Value::as_u64)
                .map(|field| accepted_fields(validator, field as usize, &path[1..], depth + 1))
                .unwrap_or_default()
        }
        "lazy" => node.inner.map(|inner| accepted_fields(validator, inner, path, depth + 1)).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Truncates text to `limit` UTF-16 units, as `String.prototype.slice` does.
pub fn js_slice(text: &str, limit: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for character in text.chars() {
        let width = character.len_utf16();
        if units + width > limit {
            // A surrogate pair cut in half keeps its high half in JavaScript; Rust strings cannot
            // hold a lone surrogate, so the character is dropped, as a JSON encoder would replace it.
            break;
        }
        units += width;
        out.push(character);
    }
    out
}

struct Described {
    field: String,
    problem: String,
}

fn describe(issue: &Issue, validator: &Validator, root: usize) -> Described {
    let field = if issue.path.is_empty() { "(arguments)".to_owned() } else { issue.path.iter().map(PathSegment::text).collect::<Vec<_>>().join(".") };
    let mut problem = issue.message.clone();
    match issue.code.as_str() {
        "unrecognized_keys" => {
            let accepted = accepted_fields(validator, root, &issue.path, 0);
            problem = format!(
                "unknown field{} {}{}",
                if issue.keys.len() == 1 { "" } else { "s" },
                issue.keys.join(", "),
                if accepted.is_empty() { String::new() } else { format!("; accepted fields: {}", accepted.join(", ")) }
            );
        }
        "invalid_value" => {
            problem =
                format!("expected one of {}", issue.values.iter().map(|value| serde_json::to_string(value).unwrap_or_default()).collect::<Vec<_>>().join(", "));
        }
        "invalid_union" => {
            let mut closest: Option<&Vec<Issue>> = None;
            for errors in &issue.errors {
                if closest.is_none_or(|best| errors.len() < best.len()) {
                    closest = Some(errors);
                }
            }
            if let Some(first) = closest.and_then(|errors| errors.first()) {
                let nested = describe(first, validator, root);
                problem = format!(
                    "{}; closest form: {}{}",
                    issue.message,
                    if nested.field == "(arguments)" { String::new() } else { format!("{}: ", nested.field) },
                    nested.problem
                );
            }
        }
        _ => {}
    }
    Described { field, problem: js_slice(&problem, 300) }
}

/// The `INVALID_ARGUMENTS` error of a tool call whose arguments failed its schema.
pub fn invalid_arguments_error(tool: &str, issues: &[Issue], validator: &Validator, examples: &Map<String, Value>) -> ToolError {
    let root = validator.root(tool).unwrap_or(0);
    let described: Vec<Described> = issues.iter().take(6).map(|issue| describe(issue, validator, root)).collect();
    let example = examples.get(tool).and_then(Value::as_str);
    let mut parts = vec![format!(
        "Invalid arguments for {tool}: {}.",
        described.iter().map(|item| format!("{}: {}", item.field, item.problem)).collect::<Vec<_>>().join("; ")
    )];
    if let Some(example) = example {
        parts.push(format!("Example: {example}."));
    }
    parts.push("The tool input schema lists every accepted field.".to_owned());
    let message = js_slice(&parts.join(" "), 1_500);
    let mut details = Map::new();
    details.insert("tool".to_owned(), json!(tool));
    details.insert("issues".to_owned(), Value::Array(described.iter().map(|item| json!({ "field": item.field, "problem": item.problem })).collect()));
    if let Some(example) = example {
        details.insert("example".to_owned(), json!(example));
    }
    ToolError::with_details("INVALID_ARGUMENTS", message, details)
}

/// The keys of an object in JavaScript order, for callers outside the validator.
pub fn ordered_keys(object: &Map<String, Value>) -> Vec<String> {
    js_keys(object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_event_selectors_like_the_node_server() {
        assert_eq!(normalize_event_selector(&json!("chaosx.nr14.1")), json!({ "kind": "event", "eventId": "chaosx.nr14.1" }));
        assert_eq!(normalize_event_selector(&json!("chaosx.nr14.*")), json!({ "kind": "namespace", "namespace": "chaosx.nr14" }));
        assert_eq!(normalize_event_selector(&json!("events/a.txt")), json!({ "kind": "file", "sourcePath": "events/a.txt" }));
        assert_eq!(normalize_event_selector(&json!({ "kind": "event", "id": "a.1" })), json!({ "kind": "event", "eventId": "a.1" }));
        assert_eq!(
            normalize_event_selector(&json!({ "path": "events/a.txt", "line": 3 })),
            json!({ "kind": "source", "sourcePath": "events/a.txt", "line": 3 })
        );
    }

    #[test]
    fn slices_by_utf16_units() {
        assert_eq!(js_slice("abc", 2), "ab");
        assert_eq!(js_slice("a\u{1F600}b", 3), "a\u{1F600}");
    }
}
