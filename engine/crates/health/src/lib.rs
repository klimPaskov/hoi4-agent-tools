//! `script_validate`, `script_guard`, `mod_health`, `error_log` and `explain_error` (packet
//! at5-health of the all-Rust port, ADR 0089 and the tool operation contract of ADR 0091).
//!
//! Each tool is one engine operation named `tool.<name>`. The operation reads the raw request
//! frame (`arguments`, `workspace` and the `config` object of server settings), does the whole
//! tool in process, and answers the `ServiceResult` the TypeScript handler used to build.
//! Each adapted file names its TypeScript source in its header and in `PROVENANCE.md`.

mod ast;
mod check;
mod context;
mod descriptions;
mod docs;
mod errorlog;
mod explain;
mod guard;
mod health;
mod hse;
mod idea_keys;
mod jsre;
mod known_mistakes;
mod paths;
mod patterns;
mod player_text;
mod popups;
mod rules;
mod util;
mod validate;
mod view;

use hoi4_core::ops::{OpContext, OpResponse, Registry};
use serde_json::Value;

use crate::view::{Config, ToolResult, View};

fn arguments_of(request: &Value) -> Value {
    request.get("arguments").cloned().unwrap_or(Value::Null)
}

fn run(request: &Value, tool: impl FnOnce(&View, &Config, &Value) -> ToolResult<Value>) -> OpResponse {
    let parsed = match view::parse(request) {
        Ok(parsed) => parsed,
        Err(error) => return error.into_response(),
    };
    let (_, view, config) = parsed;
    match tool(&view, &config, &arguments_of(request)) {
        Ok(result) => OpResponse::ok(result),
        Err(error) => error.into_response(),
    }
}

/// `hoi4.script_guard`: the files an agent wrote, checked against the documentation.
fn script_guard(view: &View, config: &Config, arguments: &Value) -> ToolResult<Value> {
    let paths: Option<Vec<String>> =
        arguments.get("paths").and_then(Value::as_array).map(|list| list.iter().filter_map(|p| p.as_str().map(str::to_string)).collect());
    let since = arguments.get("sinceMinutes").and_then(Value::as_u64).unwrap_or(120);
    let (files, candidates) = guard::guarded_files(&view.mod_root, paths.as_deref(), since, guard::now_ms())?;
    if files.is_empty() {
        return Err(view::ToolError::new(
            "SCRIPT_GUARD_NO_FILES",
            format!("No script file of the mod changed in the last {since} minutes; pass paths to name the files to check"),
        ));
    }
    let check = check::run(view);
    // Script validation catches names the engine's index cannot see, such as commands inside
    // blocks of the families it checks.
    let mut unresolved: Vec<guard::InventedName> = Vec::new();
    let mut problems: Vec<guard::Problem> = Vec::new();
    let candidates_for_validation: Vec<&String> = files.iter().filter(|file| guard::is_script_file(file)).take(50).collect();
    if !candidates_for_validation.is_empty() {
        let mut validator = validate::Validator::new(view, config);
        validator.prepare()?;
        for file in candidates_for_validation {
            let checked = validator.validate(&validate::ValidateRequest::file(file.clone(), 32))?;
            for finding in checked["findings"].as_array().into_iter().flatten() {
                if let Some(code) = finding["code"].as_str().filter(|code| rules::SCRIPT_RULE_CODES.contains(code)) {
                    problems.push(guard::Problem {
                        code: code.to_string(),
                        severity: if finding["status"] == "error" { "error" } else { "warning" },
                        path: file.clone(),
                        line: finding["line"].as_u64().unwrap_or(1),
                        message: finding["message"].as_str().unwrap_or("").to_string(),
                    });
                }
                if finding["code"] != "SCRIPT_COMMAND_UNRESOLVED" || finding["command"] == "" {
                    continue;
                }
                let kind = match finding["kind"].as_str() {
                    Some("effect") => "effect",
                    Some("trigger") => "trigger",
                    _ => continue,
                };
                let command = finding["command"].as_str().unwrap_or("").to_string();
                unresolved.push(guard::InventedName {
                    message: format!("`{command}` is neither a documented {kind} nor a scripted {kind} defined in any loaded file"),
                    name: command,
                    kind,
                    path: file.clone(),
                    line: finding["line"].as_u64().unwrap_or(1),
                    context: None,
                    suggestion: finding["suggestions"].as_array().and_then(|s| s.first()).and_then(Value::as_str).map(str::to_string),
                });
            }
        }
    }
    let data = guard::invented_names(&check, &files, candidates, &unresolved, problems);
    Ok(guard::guard_result(view, data))
}

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    registry.add_fn("tool.script_validate", |_: &OpContext, request, _| run(request, validate::script_validate_tool));
    registry.add_fn("tool.script_guard", |_: &OpContext, request, _| run(request, script_guard));
    registry.add_fn("tool.mod_health", |_: &OpContext, request, _| run(request, health::mod_health_tool));
    registry.add_fn("tool.error_log", |_: &OpContext, request, _| {
        run(request, |view, config, arguments| errorlog::error_log_tool(view, arguments, config.game_user_root.as_deref()))
    });
    registry.add_fn("tool.explain_error", |_: &OpContext, request, _| run(request, explain::explain_error_tool));
}
