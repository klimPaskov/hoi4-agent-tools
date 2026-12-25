//! The Rust server against the Node server's own answers: the tool list, and every argument case
//! the export script recorded (parsed arguments or the `INVALID_ARGUMENTS` error).

use std::path::Path;
use std::sync::Arc;

use hoi4_core::ops::{OpResponse, Registry};
use hoi4_server::arguments::{invalid_arguments_error, normalize_tool_arguments};
use hoi4_server::jsonrpc::{CallerContext, McpService};
use hoi4_server::service::{Surface, ToolService};
use hoi4_server::workspace::{Configuration, Resolver, Workspaces};
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn every_argument_case_answers_as_the_node_server() {
    let surface = Surface::embedded();
    let cases = fixture("node-argument-cases.json");
    let mut failures = Vec::new();
    let cases = cases.as_array().unwrap();
    for case in cases {
        let tool = case["tool"].as_str().unwrap();
        let arguments = normalize_tool_arguments(tool, &case["arguments"]);
        let answer = match surface.validator.parse(tool, &arguments).unwrap() {
            Ok(parsed) => json!({ "ok": parsed }),
            Err(issues) => {
                let error = invalid_arguments_error(tool, &issues, &surface.validator, &surface.examples);
                json!({ "code": error.code, "message": error.message, "details": error.details })
            }
        };
        if answer != case["answer"] {
            failures.push(format!("{tool} {}\n  node: {}\n  rust: {}", case["arguments"], case["answer"], answer));
        }
    }
    let missing = surface.validator.missing_refinements();
    assert!(
        failures.is_empty(),
        "{} of {} cases differ (unported refinements: {missing:?}):\n{}",
        failures.len(),
        cases.len(),
        failures.iter().take(40).cloned().collect::<Vec<_>>().join("\n")
    );
}

/// A release raises the version: run `npx tsx scripts/export-node-surface.ts` with it.
#[test]
fn the_recorded_surface_is_the_one_of_this_version() {
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../package.json");
    let package: Value = serde_json::from_slice(&std::fs::read(package).unwrap()).unwrap();
    assert_eq!(Surface::embedded().server_info["version"], package["version"]);
}

#[test]
fn every_schema_function_has_a_rust_port() {
    let surface = Surface::embedded();
    assert_eq!(surface.validator.missing_refinements(), &[] as &[String]);
}

fn empty_workspaces(directory: &Path) -> Workspaces {
    Workspaces::from(Resolver::create(Configuration::empty(), directory).unwrap())
}

fn caller() -> CallerContext {
    CallerContext::default()
}

#[test]
fn lists_the_node_tools_for_every_profile() {
    let surface = Surface::embedded();
    let node = fixture("node-surface.json");
    let registry = Registry::new();
    let scratch = std::env::temp_dir();
    let mut configuration = Configuration::empty();
    configuration.profiles = Some(vec!["all".to_owned()]);
    let workspaces = Workspaces::from(Resolver::create(configuration, &scratch).unwrap());
    let service = ToolService::new(surface, Arc::new(registry), &workspaces);
    let listed = service.handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }), &caller()).unwrap();
    assert_eq!(listed["result"]["tools"], node["tools"]);
    let initialized = service
        .handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }), &caller())
        .unwrap();
    assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(initialized["result"]["serverInfo"], node["initialize"]["serverInfo"]);
    assert_eq!(initialized["result"]["capabilities"], node["initialize"]["capabilities"]);
    assert_eq!(initialized["result"]["instructions"], node["initialize"]["instructions"]["all"]);

    let unconfigured = empty_workspaces(&scratch);
    let core = ToolService::new(surface, Arc::new(Registry::new()), &unconfigured);
    let names: Vec<String> = core.listed_tools().iter().map(|tool| tool["name"].as_str().unwrap().to_owned()).collect();
    assert_eq!(names.len(), 13, "{names:?}");
    let prompts = core.handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "prompts/list" }), &caller()).unwrap();
    assert_eq!(prompts["result"]["prompts"], node["prompts"]);
}

#[test]
fn dispatches_registered_operations_and_refuses_the_rest() {
    let surface = Surface::embedded();
    let mut registry = Registry::new();
    registry.add_fn("tool.reference_search", |_, request, _| {
        OpResponse {
            result: Ok(json!({
                "status": "ok", "code": "OK", "workspaceId": "docs", "filesScanned": [], "proposedFiles": [], "changedFiles": [],
                "diagnostics": [], "artifacts": [], "validation": { "passed": true, "checks": [] }, "blockers": [],
                "data": { "query": request["arguments"]["query"] },
            })),
            payload: Vec::new(),
        }
    });
    let scratch = std::env::temp_dir();
    let mut configuration = Configuration::empty();
    configuration.docs_root = Some(scratch.to_string_lossy().into_owned());
    let workspaces = Workspaces::from(Resolver::create(configuration, &scratch).unwrap());
    let service = ToolService::new(surface, Arc::new(registry), &workspaces);
    let call = |name: &str, arguments: Value| service.call_tool(name, Some(&arguments), &caller(), &service.context(None)).unwrap();

    let answer = call("hoi4.reference_search", json!({ "query": "  focus  ", "workspaceId": "docs" }));
    assert_eq!(answer["structuredContent"]["data"]["query"], "focus", "{answer}");
    assert!(answer["structuredContent"].get("filesScanned").is_none(), "compact answers drop empty lists");

    let unregistered = call("hoi4.tech_inspect", json!({ "workspaceId": "docs" }));
    assert_eq!(unregistered["isError"], true);
    assert_eq!(unregistered["structuredContent"]["code"], "WORKSPACE_CONTEXT_NOT_FOUND", "{unregistered}");

    let refused = call("hoi4.reference_search", json!({ "query": "x", "nope": 1 }));
    assert_eq!(refused["structuredContent"]["code"], "INVALID_ARGUMENTS");

    let unknown = call("hoi4.nothing", json!({}));
    assert_eq!(unknown["content"][0]["text"], "MCP error -32602: Tool hoi4.nothing not found");
}

#[test]
fn an_unregistered_operation_answers_engine_unavailable() {
    let surface = Surface::embedded();
    let registry = Registry::new();
    let scratch = std::env::temp_dir();
    let mut configuration = Configuration::empty();
    configuration.docs_root = Some(scratch.to_string_lossy().into_owned());
    let workspaces = Workspaces::from(Resolver::create(configuration, &scratch).unwrap());
    let service = ToolService::new(surface, Arc::new(registry), &workspaces);
    let answer = service.call_tool("hoi4.reference_search", Some(&json!({ "query": "x", "workspaceId": "docs" })), &caller(), &service.context(None)).unwrap();
    assert_eq!(answer["structuredContent"]["code"], "ENGINE_UNAVAILABLE", "{answer}");
    assert_eq!(answer["isError"], true);
}
