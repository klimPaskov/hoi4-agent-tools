//! `localisation_inspect`, `idea_inspect`, `system_inspect`, `unit_inspect` and `asset_inspect`:
//! the tools whose main answer the `hoi4-engine` library already computes. Each runs in process
//! and builds the `OperationResult` that the TypeScript service built from the engine's answer.
//!
//! Adapted from `src/hoi4_agent_tools/localisation/inspect.ts`, `ideas/inspect.ts`,
//! `system/inspect.ts` and the result shaping of `reference/operations.ts` (`ReferenceToolService.call`).

use std::time::Instant;

use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use serde_json::{Map, Value, json};

use crate::util::{ToolError, ToolOutcome, arg_bool, arg_str, arg_u64, arguments, elapsed_ms, envelope, registration_kind, set_check, workspace_of};

/// Asset findings players would not notice (`ASSET_INFORMATION` of `operations.ts`).
const ASSET_INFORMATION: [&str; 4] = ["ASSET_FRAMES_MISMATCH", "ASSET_TEXTURE_NONE", "ASSET_TEXTURE_EMPTY", "ASSET_FLAG_SIZE_CLOSE"];

/// The engine request fields every inspect command shares: the workspace's layers.
fn layers(workspace: &ToolWorkspace) -> Map<String, Value> {
    let mut request = Map::new();
    if let Some(game) = &workspace.game_root {
        request.insert("game".into(), json!(game));
    }
    if registration_kind(workspace) != "game" {
        request.insert("mod".into(), json!(workspace.mod_root));
    }
    request.insert("dependencies".into(), json!(workspace.dependency_roots));
    request.insert("includeDlc".into(), json!(!workspace.dlc_layers.is_empty()));
    request
}

/// Runs one engine command on its JSON request and reads its answer, or the refusal it names.
fn ask(respond: fn(&str) -> (String, u8), request: Map<String, Value>) -> Result<Value, ToolError> {
    let (text, code) = respond(&Value::Object(request).to_string());
    let answer: Value =
        serde_json::from_str(&text).map_err(|error| ToolError::new("ENGINE_UNAVAILABLE", format!("the engine answered out of shape: {error}")))?;
    if code != 0 {
        let error = &answer["error"];
        return Err(ToolError::new(error["code"].as_str().unwrap_or("ENGINE_UNAVAILABLE"), error["message"].as_str().unwrap_or("invalid request")));
    }
    Ok(answer)
}

fn did_you_mean(suggestions: &[String]) -> String {
    if suggestions.is_empty() { String::new() } else { format!("; did you mean {}?", suggestions.join(", ")) }
}

fn suggestions_of(answer: &Value) -> Vec<String> {
    answer["suggestions"].as_array().map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

/// The count of warnings in an audit (`counts`, minus the codes that are information) or, for one
/// definition, in its `problems`.
fn warnings(data: &Value, audit_key: &str, inspection_key: &str, is_information: impl Fn(&str) -> bool) -> u64 {
    match data.get(audit_key).filter(|audit| audit.is_object()) {
        Some(audit) => audit["counts"]
            .as_object()
            .map_or(0, |counts| counts.iter().filter(|(code, _)| !is_information(code)).map(|(_, count)| count.as_u64().unwrap_or(0)).sum()),
        None => {
            data[inspection_key]["problems"].as_array().map_or(0, |problems| problems.iter().filter(|problem| problem["severity"] == "warning").count() as u64)
        }
    }
}

fn problems_message(count: u64) -> String {
    if count == 0 { "No problems players would see".into() } else { format!("{count} problems players would see") }
}

/// `hoi4.localisation_inspect`.
pub fn localisation_inspect(request: &ToolRequest) -> ToolOutcome {
    let started = Instant::now();
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let mut engine = layers(workspace);
    engine.insert("mode".into(), json!(arg_str(args, "mode").unwrap_or("audit")));
    if let Some(key) = arg_str(args, "key") {
        engine.insert("key".into(), json!(key));
    }
    if let Some(language) = arg_str(args, "language") {
        engine.insert("language".into(), json!(language));
    }
    engine.insert("limit".into(), json!(arg_u64(args, "limit", 5)));
    let mut answer = ask(hoi4_engine::localisation::respond_json, engine)?;
    if answer["key"]["found"] == false {
        let suggestions = suggestions_of(&answer["key"]);
        let key = arg_str(args, "key").unwrap_or("");
        return Err(ToolError::new("LOCALISATION_KEY_NOT_FOUND", format!("No language defines {key}{}", did_you_mean(&suggestions)))
            .with("key", key)
            .with("suggestions", json!(suggestions))
            .with("mentions", answer["key"]["mentions"].as_array().map_or(0, Vec::len)));
    }
    answer["durationMs"] = json!(elapsed_ms(started));
    let mut result = envelope(&workspace.id, answer.clone());
    result.insert("code".into(), json!("LOCALISATION_INSPECTED"));
    if let Some(audit) = answer.get("audit").filter(|audit| audit.is_object()) {
        // Information (text shown as written on purpose) is not a problem players see.
        let count: u64 = audit["counts"].as_object().map_or(0, |counts| {
            counts
                .iter()
                .filter(|(code, _)| *code != "LOC_SCRIPTED_TEXT_LITERAL" && *code != "LOC_PLACEHOLDER_MISSING")
                .map(|(_, count)| count.as_u64().unwrap_or(0))
                .sum()
        });
        let message =
            if count == 0 { "No localisation problems players would see".to_owned() } else { format!("{count} localisation problems players would see") };
        set_check(&mut result, "localisation-audit", count == 0, &message);
    }
    Ok(result)
}

/// `hoi4.idea_inspect`.
pub fn idea_inspect(request: &ToolRequest) -> ToolOutcome {
    let started = Instant::now();
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let kind = arg_str(args, "kind").unwrap_or("idea");
    let audit = arg_bool(args, "audit", false);
    let mut engine = layers(workspace);
    engine.insert("kind".into(), json!(kind));
    if let Some(id) = arg_str(args, "id") {
        engine.insert("id".into(), json!(id));
    }
    engine.insert("audit".into(), json!(audit));
    engine.insert("limit".into(), json!(arg_u64(args, "limit", 5)));
    let answer = ask(hoi4_engine::ideas::respond_json, engine)?;
    let data = if audit {
        json!({ "audit": answer, "durationMs": elapsed_ms(started) })
    } else {
        if answer["found"] == false {
            let suggestions = suggestions_of(&answer);
            let id = arg_str(args, "id").unwrap_or("");
            return Err(ToolError::new(
                if kind == "idea" { "IDEA_NOT_FOUND" } else { "CHARACTER_NOT_FOUND" },
                format!("No loaded file defines the {kind} {id}{}", did_you_mean(&suggestions)),
            )
            .with("id", id)
            .with("suggestions", json!(suggestions)));
        }
        json!({ "inspection": answer, "durationMs": elapsed_ms(started) })
    };
    let mut result = envelope(&workspace.id, data.clone());
    result.insert("code".into(), json!(if audit { "IDEAS_AUDITED" } else { "IDEA_INSPECTED" }));
    // A missing name may be intended (generic leaders), so it is information, not a problem.
    let count = warnings(&data, "audit", "inspection", |code| code.ends_with("_NAME_MISSING"));
    set_check(&mut result, "idea-checks", count == 0, &problems_message(count));
    Ok(result)
}

/// One of `system_inspect`, `unit_inspect` and `asset_inspect`.
struct Group {
    respond: fn(&str) -> (String, u8),
    not_found: &'static str,
    inspected: &'static str,
    audited: &'static str,
    check: &'static str,
    information: fn(&str) -> bool,
}

fn inspect_group(request: &ToolRequest, group: &Group) -> ToolOutcome {
    let started = Instant::now();
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let kind = arg_str(args, "kind").unwrap_or("");
    let audit = arg_bool(args, "audit", false);
    let mut engine = layers(workspace);
    engine.insert("kind".into(), json!(kind));
    if let Some(id) = arg_str(args, "id") {
        engine.insert("id".into(), json!(id));
    }
    engine.insert("audit".into(), json!(audit));
    engine.insert("limit".into(), json!(arg_u64(args, "limit", 5)));
    let answer = ask(group.respond, engine)?;
    let data = if audit {
        json!({ "audit": answer, "durationMs": elapsed_ms(started) })
    } else {
        if answer["found"] == false {
            let suggestions = suggestions_of(&answer);
            let id = arg_str(args, "id").unwrap_or("");
            return Err(ToolError::new(group.not_found, format!("No loaded {kind} file defines {id}{}", did_you_mean(&suggestions)))
                .with("kind", kind)
                .with("id", id)
                .with("suggestions", json!(suggestions)));
        }
        json!({ "inspection": answer, "durationMs": elapsed_ms(started) })
    };
    let mut result = envelope(&workspace.id, data.clone());
    result.insert("code".into(), json!(if audit { group.audited } else { group.inspected }));
    let count = warnings(&data, "audit", "inspection", group.information);
    set_check(&mut result, group.check, count == 0, &problems_message(count));
    Ok(result)
}

/// `hoi4.system_inspect`.
pub fn system_inspect(request: &ToolRequest) -> ToolOutcome {
    inspect_group(
        request,
        &Group {
            respond: hoi4_engine::system::respond_json,
            not_found: "SYSTEM_DEFINITION_NOT_FOUND",
            inspected: "SYSTEM_INSPECTED",
            audited: "SYSTEM_AUDITED",
            check: "system-checks",
            // Missing names and undocumented hooks may be intended, so they are information.
            information: |code| code == "SYSTEM_NAME_MISSING" || code == "ON_ACTION_HOOK_UNDOCUMENTED",
        },
    )
}

/// `hoi4.unit_inspect`.
pub fn unit_inspect(request: &ToolRequest) -> ToolOutcome {
    inspect_group(
        request,
        &Group {
            respond: hoi4_engine::system::respond_units_json,
            not_found: "UNIT_DEFINITION_NOT_FOUND",
            inspected: "UNIT_INSPECTED",
            audited: "UNIT_AUDITED",
            check: "unit-checks",
            // A missing name or description may be intended, so it is information.
            information: |code| code == "UNIT_NAME_MISSING",
        },
    )
}

/// `hoi4.asset_inspect`.
pub fn asset_inspect(request: &ToolRequest) -> ToolOutcome {
    inspect_group(
        request,
        &Group {
            respond: hoi4_engine::assets::respond_json,
            not_found: "ASSET_NOT_FOUND",
            inspected: "ASSET_INSPECTED",
            audited: "ASSET_AUDITED",
            check: "asset-checks",
            information: |code| ASSET_INFORMATION.contains(&code),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_warnings_of_one_definition_and_of_an_audit() {
        let one = json!({ "inspection": { "problems": [{ "severity": "warning" }, { "severity": "info" }, { "severity": "warning" }] } });
        assert_eq!(warnings(&one, "audit", "inspection", |_| false), 2);
        let audit = json!({ "audit": { "counts": { "IDEA_NAME_MISSING": 4, "IDEA_ICON_MISSING": 3 } } });
        assert_eq!(warnings(&audit, "audit", "inspection", |code| code.ends_with("_NAME_MISSING")), 3);
    }

    #[test]
    fn suggests_names_in_the_refusal_text() {
        assert_eq!(did_you_mean(&["a".into(), "b".into()]), "; did you mean a, b?");
        assert_eq!(did_you_mean(&[]), "");
    }
}
