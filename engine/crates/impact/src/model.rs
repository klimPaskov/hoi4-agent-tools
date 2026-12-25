//! The declared inputs of the mechanic, package and scenario tools: the shared scenario, the
//! mechanic case, the package manifest and the scenario suite, with the validation `zod` does in
//! `src/hoi4_agent_tools/schemas/{analysis,scenarios}.ts` and `core/condition-schema.ts`.
//!
//! The server validates the arguments of a call before an operation runs, so this validation is
//! used for what the operations read themselves: scenario suites stored in the workspace.

use serde::Deserialize;
use serde_json::{Map, Value};

pub type Checked<T> = Result<T, String>;

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn string_between(value: &Value, min: usize, max: usize, what: &str) -> Checked<String> {
    let text = value.as_str().ok_or_else(|| format!("{what}: Invalid input: expected string"))?;
    let length = units(text);
    if length < min || length > max {
        return Err(format!("{what}: String must contain {min} to {max} characters"));
    }
    Ok(text.to_string())
}

fn identifier(value: &Value, what: &str) -> Checked<String> {
    string_between(value, 1, 512, what)
}

fn object<'a>(value: &'a Value, what: &str) -> Checked<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| format!("{what}: Invalid input: expected object"))
}

fn strict(map: &Map<String, Value>, allowed: &[&str], what: &str) -> Checked<()> {
    match map.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(format!("{what}: Unrecognized key: \"{key}\"")),
        None => Ok(()),
    }
}

fn scalar(value: &Value, max: usize, what: &str) -> Checked<()> {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
        Value::String(text) if units(text) <= max => Ok(()),
        _ => Err(format!("{what}: Invalid input")),
    }
}

fn scenario_value(value: &Value, max: usize, what: &str) -> Checked<()> {
    match value {
        Value::Array(items) if items.len() <= 10_000 => items.iter().try_for_each(|item| scalar(item, max, what)),
        other => scalar(other, max, what),
    }
}

fn scenario_state(value: &Value, what: &str) -> Checked<()> {
    let map = object(value, what)?;
    if map.len() > 10_000 {
        return Err(format!("{what}: Scenario state has too many keys"));
    }
    for (key, entry) in map {
        if key.is_empty() || units(key) > 1024 {
            return Err(format!("{what}: Invalid key"));
        }
        scenario_value(entry, 4096, what)?;
    }
    Ok(())
}

fn string_list(value: &Value, item_min: usize, item_max: usize, max_len: usize, what: &str) -> Checked<()> {
    let items = value.as_array().ok_or_else(|| format!("{what}: Invalid input: expected array"))?;
    if items.len() > max_len {
        return Err(format!("{what}: Too big"));
    }
    items.iter().try_for_each(|item| string_between(item, item_min, item_max, what).map(|_| ()))
}

const SCOPE_TYPES: &[&str] = &["country", "state", "character", "unit_leader", "operative", "strategic_region", "province", "unknown"];

fn scope_binding(value: &Value) -> Checked<()> {
    let map = object(value, "scope")?;
    strict(map, &["id", "type", "actor", "state", "flags", "eventTargets", "weight"], "scope")?;
    identifier(map.get("id").ok_or("scope: id is required")?, "scope id")?;
    if let Some(kind) = map.get("type")
        && !kind.as_str().is_some_and(|kind| SCOPE_TYPES.contains(&kind))
    {
        return Err("scope: Invalid option for type".into());
    }
    if let Some(actor) = map.get("actor") {
        string_between(actor, 0, 256, "scope actor")?;
    }
    scenario_state(map.get("state").ok_or("scope: state is required")?, "scope state")?;
    if let Some(flags) = map.get("flags") {
        string_list(flags, 1, 512, 10_000, "scope flags")?;
    }
    if let Some(targets) = map.get("eventTargets") {
        for entry in object(targets, "eventTargets")?.iter() {
            string_between(entry.1, 0, 512, "eventTarget")?;
            if units(entry.0) > 512 {
                return Err("eventTargets: key too long".into());
            }
        }
    }
    if let Some(weight) = map.get("weight") {
        match weight {
            Value::Number(_) => {}
            Value::String(text) if units(text) <= 1024 => {}
            _ => return Err("scope weight: Invalid input".into()),
        }
    }
    Ok(())
}

/// `sharedScenarioSchema`.
pub fn validate_scenario(value: &Value) -> Checked<()> {
    let map = object(value, "scenario")?;
    strict(
        map,
        &[
            "id",
            "actor",
            "date",
            "controls",
            "state",
            "flags",
            "eventTargets",
            "scopes",
            "candidateOverrides",
            "closedFlags",
            "schemaVersion",
            "globalFlags",
            "scopeCatalogs",
        ],
        "scenario",
    )?;
    if map.get("schemaVersion").and_then(Value::as_str) != Some("1.0") {
        return Err("scenario: schemaVersion must be 1.0".into());
    }
    identifier(map.get("id").ok_or("scenario: id is required")?, "scenario id")?;
    if let Some(actor) = map.get("actor") {
        string_between(actor, 0, 256, "scenario actor")?;
    }
    if let Some(date) = map.get("date") {
        string_between(date, 0, 64, "scenario date")?;
    }
    if let Some(controls) = map.get("controls") {
        let controls = object(controls, "controls")?;
        if controls.len() > 2_048 {
            return Err("controls: Too many declared state controllers".into());
        }
        for (state, tag) in controls {
            let state_ok = !state.is_empty() && state.len() <= 9 && !state.starts_with('0') && state.bytes().all(|byte| byte.is_ascii_digit());
            let tag_ok = tag.as_str().is_some_and(|tag| tag.len() == 3 && tag.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()));
            if !state_ok || !tag_ok {
                return Err("controls: Invalid controller".into());
            }
        }
    }
    scenario_state(map.get("state").ok_or("scenario: state is required")?, "scenario state")?;
    if let Some(flags) = map.get("flags") {
        string_list(flags, 1, 512, 10_000, "flags")?;
    }
    if let Some(targets) = map.get("eventTargets") {
        for entry in object(targets, "eventTargets")?.iter() {
            string_between(entry.1, 0, 512, "eventTarget")?;
            if units(entry.0) > 512 {
                return Err("eventTargets: key too long".into());
            }
        }
    }
    if let Some(scopes) = map.get("scopes") {
        let scopes = object(scopes, "scopes")?;
        if scopes.len() > 64 {
            return Err("scopes: Too many declared scopes".into());
        }
        for (key, binding) in scopes {
            if key.is_empty() || units(key) > 128 {
                return Err("scopes: Invalid scope key".into());
            }
            scope_binding(binding)?;
        }
    }
    if let Some(overrides) = map.get("candidateOverrides") {
        for entry in object(overrides, "candidateOverrides")?.iter() {
            if units(entry.0) > 512 || !entry.1.is_boolean() {
                return Err("candidateOverrides: Invalid override".into());
            }
        }
    }
    if let Some(closed) = map.get("closedFlags")
        && !closed.is_boolean()
    {
        return Err("closedFlags: expected boolean".into());
    }
    if let Some(flags) = map.get("globalFlags") {
        string_list(flags, 1, 512, 10_000, "globalFlags")?;
    }
    if let Some(catalogs) = map.get("scopeCatalogs") {
        for (key, catalog) in object(catalogs, "scopeCatalogs")? {
            if key.is_empty() || units(key) > 512 {
                return Err("scopeCatalogs: Invalid key".into());
            }
            let catalog = object(catalog, "scopeCatalog")?;
            strict(catalog, &["complete", "members"], "scopeCatalog")?;
            if !catalog.get("complete").is_some_and(Value::is_boolean) {
                return Err("scopeCatalog: complete must be a boolean".into());
            }
            string_list(catalog.get("members").ok_or("scopeCatalog: members is required")?, 1, 512, 2_048, "scopeCatalog members")?;
        }
    }
    Ok(())
}

fn assertion_path(value: &Value) -> Checked<()> {
    let map = object(value, "path")?;
    strict(map, &["scope", "key"], "path")?;
    if let Some(scope) = map.get("scope") {
        identifier(scope, "scope")?;
    }
    identifier(map.get("key").ok_or("path: key is required")?, "key")?;
    Ok(())
}

fn non_negative(value: Option<&Value>, what: &str) -> Checked<()> {
    match value.and_then(Value::as_f64) {
        Some(number) if number >= 0.0 => Ok(()),
        _ => Err(format!("{what}: expected a non-negative number")),
    }
}

fn step_index(value: Option<&Value>, what: &str) -> Checked<()> {
    match value {
        Some(Value::Number(number)) if number.as_u64().is_some() || number.as_f64().is_some_and(|float| float.fract() == 0.0 && float >= 0.0) => Ok(()),
        _ => Err(format!("{what}: expected a non-negative integer")),
    }
}

/// `mechanicAssertionSchema`.
pub fn validate_assertion(value: &Value) -> Checked<()> {
    let map = object(value, "assertion")?;
    identifier(map.get("id").ok_or("assertion: id is required")?, "assertion id")?;
    let kind = map.get("kind").and_then(Value::as_str).ok_or("assertion: kind is required")?;
    let paths = |name: &str, min: usize, max: usize| -> Checked<()> {
        let list = map.get(name).and_then(Value::as_array).ok_or_else(|| format!("assertion: {name} is required"))?;
        if list.len() < min || list.len() > max {
            return Err(format!("assertion: {name} needs {min} to {max} paths"));
        }
        list.iter().try_for_each(assertion_path)
    };
    match kind {
        "equals" | "end_state" => {
            strict(map, &["id", "kind", "path", "expected"], "assertion")?;
            assertion_path(map.get("path").ok_or("assertion: path is required")?)?;
            scalar(map.get("expected").ok_or("assertion: expected is required")?, 4096, "expected")
        }
        "conservation" => {
            strict(map, &["id", "kind", "paths", "tolerance"], "assertion")?;
            paths("paths", 2, 64)?;
            match map.get("tolerance") {
                None => Ok(()),
                other => non_negative(other, "tolerance"),
            }
        }
        "array_alignment" => {
            strict(map, &["id", "kind", "paths"], "assertion")?;
            paths("paths", 2, 32)
        }
        "affordability" | "single_payment" => {
            strict(map, &["id", "kind", "balance", "cost"], "assertion")?;
            assertion_path(map.get("balance").ok_or("assertion: balance is required")?)?;
            non_negative(map.get("cost"), "cost")
        }
        "repeated_setup" => {
            strict(map, &["id", "kind", "firstStep", "secondStep"], "assertion")?;
            step_index(map.get("firstStep"), "firstStep")?;
            step_index(map.get("secondStep"), "secondStep")
        }
        "exclusive_flags" => {
            strict(map, &["id", "kind", "scope", "flags"], "assertion")?;
            if let Some(scope) = map.get("scope") {
                identifier(scope, "scope")?;
            }
            let flags = map.get("flags").and_then(Value::as_array).ok_or("assertion: flags is required")?;
            if flags.len() < 2 || flags.len() > 64 {
                return Err("assertion: flags needs 2 to 64 entries".into());
            }
            flags.iter().try_for_each(|flag| identifier(flag, "flag").map(|_| ()))
        }
        "cleanup" => {
            strict(map, &["id", "kind", "scope", "flags", "targets"], "assertion")?;
            if let Some(scope) = map.get("scope") {
                identifier(scope, "scope")?;
            }
            for name in ["flags", "targets"] {
                if let Some(list) = map.get(name) {
                    let list = list.as_array().ok_or_else(|| format!("assertion: {name} must be an array"))?;
                    if list.len() > 64 {
                        return Err(format!("assertion: {name} is too long"));
                    }
                    list.iter().try_for_each(|entry| identifier(entry, name).map(|_| ()))?;
                }
            }
            Ok(())
        }
        _ => Err("assertion: Invalid discriminator value".into()),
    }
}

/// `mechanicCaseSchema`.
pub fn validate_mechanic_case(value: &Value) -> Checked<()> {
    let map = object(value, "mechanic case")?;
    strict(map, &["id", "scenario", "steps", "assertions"], "mechanic case")?;
    identifier(map.get("id").ok_or("mechanic case: id is required")?, "case id")?;
    validate_scenario(map.get("scenario").ok_or("mechanic case: scenario is required")?)?;
    let steps = map.get("steps").and_then(Value::as_array).ok_or("mechanic case: steps is required")?;
    if steps.is_empty() || steps.len() > 128 {
        return Err("mechanic case: steps needs 1 to 128 entries".into());
    }
    for step in steps {
        let step = object(step, "step")?;
        match step.get("kind").and_then(Value::as_str) {
            Some("effect") => {
                strict(step, &["kind", "source", "repeat"], "step")?;
                let source = object(step.get("source").ok_or("step: source is required")?, "source")?;
                strict(source, &["kind", "id", "option"], "source")?;
                if !source
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| ["scripted_effect", "event_option", "decision", "focus_reward"].contains(&kind))
                {
                    return Err("source: Invalid option for kind".into());
                }
                identifier(source.get("id").ok_or("source: id is required")?, "source id")?;
                if let Some(option) = source.get("option") {
                    identifier(option, "source option")?;
                }
                if let Some(repeat) = step.get("repeat") {
                    match repeat.as_f64() {
                        Some(number) if number.fract() == 0.0 && (1.0..=8.0).contains(&number) => {}
                        _ => return Err("step: repeat must be an integer from 1 to 8".into()),
                    }
                }
            }
            Some("advance_days") => {
                strict(step, &["kind", "days"], "step")?;
                match step.get("days").and_then(Value::as_f64) {
                    Some(number) if number.fract() == 0.0 && (0.0..=36_500.0).contains(&number) => {}
                    _ => return Err("step: days must be an integer from 0 to 36500".into()),
                }
            }
            _ => return Err("step: Invalid discriminator value".into()),
        }
    }
    let assertions = map.get("assertions").and_then(Value::as_array).ok_or("mechanic case: assertions is required")?;
    if assertions.is_empty() || assertions.len() > 256 {
        return Err("mechanic case: assertions needs 1 to 256 entries".into());
    }
    assertions.iter().try_for_each(validate_assertion)
}

fn manifest_token(value: &Value, what: &str) -> Checked<()> {
    let ok = value.as_str().is_some_and(|text| {
        !text.is_empty() && text.len() <= 512 && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
    });
    if ok { Ok(()) } else { Err(format!("{what}: Invalid string")) }
}

/// `workspaceRelativePathSchema`.
pub fn relative_path(value: &Value, what: &str) -> Checked<()> {
    let text = string_between(value, 1, 1024, what)?;
    let bytes = text.as_bytes();
    if text.contains('\0') {
        return Err(format!("{what}: Path contains a NUL byte"));
    }
    if (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':') || text.starts_with('/') || text.starts_with('\\') {
        return Err(format!("{what}: Path must be workspace-relative"));
    }
    if text.replace('\\', "/").split('/').any(|part| part == "..") {
        return Err(format!("{what}: Parent path segments are forbidden"));
    }
    Ok(())
}

fn manifest_item(value: &Value) -> Checked<()> {
    let map = object(value, "manifest item")?;
    strict(map, &["kind", "id"], "manifest item")?;
    manifest_token(map.get("kind").ok_or("manifest item: kind is required")?, "kind")?;
    manifest_token(map.get("id").ok_or("manifest item: id is required")?, "id")
}

fn bounded_list<'a>(map: &'a Map<String, Value>, name: &str, max: usize) -> Checked<&'a [Value]> {
    match map.get(name) {
        None => Ok(&[]),
        Some(Value::Array(items)) if items.len() <= max => Ok(items),
        _ => Err(format!("manifest: {name} must be an array of at most {max} entries")),
    }
}

/// `packageManifestSchema`.
pub fn validate_manifest(value: &Value) -> Checked<()> {
    let map = object(value, "manifest")?;
    strict(map, &["schemaVersion", "id", "definitions", "calls", "registrations", "localisation", "assets", "requiredCases"], "manifest")?;
    if map.get("schemaVersion").and_then(Value::as_str) != Some("1.0") {
        return Err("manifest: schemaVersion must be 1.0".into());
    }
    manifest_token(map.get("id").ok_or("manifest: id is required")?, "id")?;
    bounded_list(map, "definitions", 2_048)?.iter().try_for_each(manifest_item)?;
    for call in bounded_list(map, "calls", 2_048)? {
        let call = object(call, "call")?;
        strict(call, &["from", "to"], "call")?;
        manifest_item(call.get("from").ok_or("call: from is required")?)?;
        manifest_item(call.get("to").ok_or("call: to is required")?)?;
    }
    for registration in bounded_list(map, "registrations", 2_048)? {
        let registration = object(registration, "registration")?;
        strict(registration, &["path", "token"], "registration")?;
        relative_path(registration.get("path").ok_or("registration: path is required")?, "path")?;
        manifest_token(registration.get("token").ok_or("registration: token is required")?, "token")?;
    }
    bounded_list(map, "localisation", 2_048)?.iter().try_for_each(|entry| manifest_token(entry, "localisation"))?;
    bounded_list(map, "assets", 2_048)?.iter().try_for_each(|entry| relative_path(entry, "asset"))?;
    for required in bounded_list(map, "requiredCases", 512)? {
        let required = object(required, "requiredCase")?;
        strict(required, &["suite", "caseId"], "requiredCase")?;
        relative_path(required.get("suite").ok_or("requiredCase: suite is required")?, "suite")?;
        manifest_token(required.get("caseId").ok_or("requiredCase: caseId is required")?, "caseId")?;
    }
    Ok(())
}

pub const SUITE_TOOLS: &[&str] = &[
    "hoi4.impact_inspect",
    "hoi4.decision_inspect",
    "hoi4.event_inspect",
    "hoi4.event_render",
    "hoi4.tech_inspect",
    "hoi4.tech_render",
    "hoi4.probability_inspect",
    "hoi4.probability_analyze",
    "hoi4.focus_inspect",
    "hoi4.focus_render",
    "hoi4.gui_inspect",
    "hoi4.gui_render",
    "hoi4.map_inspect",
];

fn suite_case_metadata(map: &Map<String, Value>) -> Checked<()> {
    for item in bounded_list(map, "sourceSelectors", 64)? {
        manifest_item(item)?;
    }
    for assertion in bounded_list(map, "assertions", 64)? {
        let assertion = object(assertion, "case assertion")?;
        strict(assertion, &["id", "path", "expected"], "case assertion")?;
        identifier(assertion.get("id").ok_or("case assertion: id is required")?, "id")?;
        let path = assertion.get("path").and_then(Value::as_array).ok_or("case assertion: path is required")?;
        if path.is_empty() || path.len() > 16 {
            return Err("case assertion: path needs 1 to 16 entries".into());
        }
        path.iter().try_for_each(|segment| identifier(segment, "path segment").map(|_| ()))?;
        scalar(assertion.get("expected").ok_or("case assertion: expected is required")?, 4096, "expected")?;
    }
    if let Some(views) = map.get("views") {
        let views = views.as_array().ok_or("views must be an array")?;
        if views.len() > 3 || !views.iter().all(|view| view.as_str().is_some_and(|view| ["summary", "artifacts", "diagnostics"].contains(&view))) {
            return Err("views: Invalid views".into());
        }
    }
    Ok(())
}

/// `scenarioSuiteSchema`: the case ids of a valid suite.
pub fn validate_suite(value: &Value) -> Checked<Vec<String>> {
    let map = object(value, "suite")?;
    strict(map, &["schemaVersion", "id", "cases"], "suite")?;
    if map.get("schemaVersion").and_then(Value::as_str) != Some("1.0") {
        return Err("suite: schemaVersion must be 1.0".into());
    }
    identifier(map.get("id").ok_or("suite: id is required")?, "suite id")?;
    let cases = map.get("cases").and_then(Value::as_array).ok_or("suite: cases is required")?;
    if cases.is_empty() || cases.len() > 10_000 {
        return Err("suite: cases needs 1 to 10000 entries".into());
    }
    let mut ids: Vec<String> = Vec::with_capacity(cases.len());
    let mut seen = std::collections::HashSet::new();
    for case in cases {
        let case = object(case, "case")?;
        let id = identifier(case.get("id").ok_or("case: id is required")?, "case id")?;
        match case.get("domain").and_then(Value::as_str) {
            Some("mechanic") => {
                strict(case, &["domain", "id", "test", "sourceSelectors", "assertions", "views"], "case")?;
                validate_mechanic_case(case.get("test").ok_or("case: test is required")?)?;
            }
            Some("package") => {
                strict(case, &["domain", "id", "manifest", "sourceSelectors", "assertions", "views"], "case")?;
                validate_manifest(case.get("manifest").ok_or("case: manifest is required")?)?;
            }
            Some("tool") => {
                strict(case, &["domain", "id", "tool", "arguments", "sourceSelectors", "assertions", "views"], "case")?;
                if !case.get("tool").and_then(Value::as_str).is_some_and(|tool| SUITE_TOOLS.contains(&tool)) {
                    return Err("case: Invalid tool".into());
                }
                for key in object(case.get("arguments").ok_or("case: arguments is required")?, "arguments")?.keys() {
                    if units(key) > 256 {
                        return Err("arguments: key too long".into());
                    }
                }
            }
            _ => return Err("case: Invalid discriminator value".into()),
        }
        suite_case_metadata(case)?;
        if !seen.insert(id.clone()) {
            return Err("cases: Suite case ids must be unique".into());
        }
        ids.push(id);
    }
    Ok(ids)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequiredCase {
    pub suite: String,
    pub case_id: String,
}
