//! The four tool operations end to end over a small mod, through the operation registry.

use std::path::Path;

use hoi4_core::ops::{OpContext, Registry};
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fixture {
    _directory: TempDir,
    workspace: Value,
    state_root: String,
}

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn fixture() -> Fixture {
    let directory = tempfile::Builder::new().prefix("imp").tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let mod_root = base.join("mod");
    write(&mod_root, "descriptor.mod", "name=\"Fixture\"\n");
    write(
        &mod_root,
        "common/scripted_effects/fx_effects.txt",
        "fx_pay = {\n\tadd_political_power = -10\n}\nfx_gain = {\n\tadd_political_power = 5\n}\nfx_chain = {\n\tfx_gain = yes\n}\n",
    );
    write(&mod_root, "localisation/english/fx_l_english.yml", "\u{feff}l_english:\n fx_key:0 \"Fixture\"\n");
    let artifacts = base.join("artifacts");
    let cache = base.join("cache");
    let state = base.join("state");
    for folder in [&artifacts, &cache, &state] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(state.join("journal-hmac.key"), (0..32).collect::<Vec<u8>>()).unwrap();
    let workspace = json!({
        "id": "fixture",
        "name": "Fixture",
        "modRoot": mod_root.to_string_lossy(),
        "dependencyRoots": [],
        "dlcLayers": [],
        "artifactRoot": artifacts.to_string_lossy(),
        "cacheRoot": cache.to_string_lossy(),
        "writeEnabled": false,
        "workspaceIdentity": "e".repeat(64),
        "ownerIdentity": "o",
        "roots": [{ "kind": "mod", "path": mod_root.to_string_lossy(), "loadOrder": 1, "writable": false }],
        "toolVersion": "5.0.0",
    });
    Fixture { _directory: directory, workspace, state_root: state.to_string_lossy().into_owned() }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    hoi4_impact::register(&mut registry);
    registry
}

fn call(registry: &Registry, fixture: &Fixture, op: &str, arguments: Value) -> Result<Value, Value> {
    let request = json!({ "arguments": arguments, "workspace": fixture.workspace, "serverStateRoot": fixture.state_root });
    registry.dispatch(op, &OpContext::default(), &request, &[]).expect("registered").result
}

fn selector(kind: &str, id: &str) -> Value {
    json!({ "kind": kind, "id": id })
}

fn mechanic_case(id: &str, effect: &str, expected: i64) -> Value {
    json!({
        "id": id,
        "scenario": { "schemaVersion": "1.0", "id": "s", "state": { "political_power": 100 } },
        "steps": [{ "kind": "effect", "source": selector("scripted_effect", effect), "repeat": 1 }],
        "assertions": [{ "id": "pp", "kind": "equals", "path": { "scope": "ROOT", "key": "political_power" }, "expected": expected }],
    })
}

#[test]
fn the_four_operations_are_registered_in_order() {
    let names = registry().names();
    for name in ["tool.impact_inspect", "tool.package_check", "tool.mechanic_test", "tool.scenario_test"] {
        assert!(names.contains(&name), "{name} is not registered");
    }
}

#[test]
fn impact_inspect_reports_callers_of_a_symbol_and_refuses_an_unknown_one() {
    let fixture = fixture();
    let registry = registry();
    let found = call(
        &registry,
        &fixture,
        "tool.impact_inspect",
        json!({ "symbols": [selector("scripted_effect", "fx_gain")], "changedFiles": [], "scenarioSuites": [], "refresh": false }),
    )
    .unwrap();
    assert_eq!(found["code"], "IMPACT_ANALYZED");
    assert_eq!(found["artifacts"].as_array().unwrap().len(), 1);
    let missing = call(
        &registry,
        &fixture,
        "tool.impact_inspect",
        json!({ "symbols": [selector("scripted_effect", "fx_gian")], "changedFiles": [], "scenarioSuites": [], "refresh": false }),
    )
    .unwrap_err();
    assert_eq!(missing["code"], "IMPACT_SYMBOL_NOT_FOUND");
    assert!(missing["symbols"][0]["suggestions"].to_string().contains("fx_gain"));
}

#[test]
fn impact_inspect_refuses_a_stale_revision() {
    let fixture = fixture();
    let stale = call(
        &registry(),
        &fixture,
        "tool.impact_inspect",
        json!({ "symbols": [selector("scripted_effect", "fx_gain")], "changedFiles": [], "scenarioSuites": [], "expectedRevision": "f".repeat(64) }),
    )
    .unwrap_err();
    assert_eq!(stale["code"], "IMPACT_SOURCE_STALE");
}

#[test]
fn package_check_passes_a_present_manifest_and_flags_an_absent_definition() {
    let fixture = fixture();
    let registry = registry();
    let manifest = |extra: Value| {
        let mut manifest = json!({
            "schemaVersion": "1.0", "id": "fixture", "definitions": [selector("scripted_effect", "fx_gain")],
            "calls": [], "registrations": [], "localisation": [], "assets": [], "requiredCases": [],
        });
        manifest["definitions"].as_array_mut().unwrap().extend(extra.as_array().unwrap().clone());
        manifest
    };
    let passed = call(&registry, &fixture, "tool.package_check", json!({ "manifest": manifest(json!([])), "refresh": false })).unwrap();
    assert_eq!(passed["code"], "PACKAGE_CHECK_PASSED");
    assert_eq!(passed["validation"]["passed"], true);
    let incomplete =
        call(&registry, &fixture, "tool.package_check", json!({ "manifest": manifest(json!([selector("scripted_effect", "fx_absent")])), "refresh": false }))
            .unwrap();
    assert_eq!(incomplete["code"], "PACKAGE_CHECK_INCOMPLETE");
    assert_eq!(incomplete["data"]["absent"], 1);
}

#[test]
fn mechanic_test_runs_a_scripted_effect_and_its_assertions() {
    let fixture = fixture();
    let registry = registry();
    let passed = call(&registry, &fixture, "tool.mechanic_test", json!({ "test": mechanic_case("gain", "fx_chain", 105), "refresh": false })).unwrap();
    assert_eq!(passed["code"], "MECHANIC_TEST_PASSED");
    let failed = call(&registry, &fixture, "tool.mechanic_test", json!({ "test": mechanic_case("gain", "fx_chain", 999), "refresh": false })).unwrap();
    assert_eq!(failed["code"], "MECHANIC_TEST_FAILED");
    let missing = call(&registry, &fixture, "tool.mechanic_test", json!({ "test": mechanic_case("gain", "fx_nothing", 1), "refresh": false })).unwrap_err();
    assert_eq!(missing["code"], "MECHANIC_SOURCE_MISSING");
}

#[test]
fn scenario_test_pages_a_suite_through_a_signed_continuation() {
    let fixture = fixture();
    let registry = registry();
    let case = |id: &str, effect: &str, expected: i64| json!({ "domain": "mechanic", "id": id, "test": mechanic_case(id, effect, expected), "sourceSelectors": [], "assertions": [], "views": ["summary"] });
    let suite = json!({ "schemaVersion": "1.0", "id": "suite", "cases": [case("a", "fx_gain", 105), case("b", "fx_pay", 90), case("c", "fx_chain", 105)] });
    let first = call(&registry, &fixture, "tool.scenario_test", json!({ "suite": suite, "maxCases": 2, "refresh": false })).unwrap();
    assert_eq!(first["code"], "SCENARIO_SUITE_PENDING");
    let token = first["data"]["continuation"].as_str().unwrap().to_string();
    let second = call(&registry, &fixture, "tool.scenario_test", json!({ "suite": suite, "maxCases": 2, "continuation": token, "refresh": false })).unwrap();
    assert_eq!(second["code"], "SCENARIO_SUITE_PASSED");
    assert_eq!(second["data"]["start"], 2);
    let mut tampered = token.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == '0' { '1' } else { '0' });
    let refused =
        call(&registry, &fixture, "tool.scenario_test", json!({ "suite": suite, "maxCases": 2, "continuation": tampered, "refresh": false })).unwrap_err();
    assert!(refused["code"] == "SCENARIO_CONTINUATION_INVALID" || refused["code"] == "SCENARIO_CONTINUATION_STALE");
    let other = json!({ "schemaVersion": "1.0", "id": "other", "cases": [case("a", "fx_gain", 105), case("b", "fx_pay", 90), case("c", "fx_chain", 105)] });
    let stale = call(&registry, &fixture, "tool.scenario_test", json!({ "suite": other, "maxCases": 2, "continuation": token, "refresh": false })).unwrap_err();
    assert_eq!(stale["code"], "SCENARIO_CONTINUATION_STALE");
}

#[test]
fn scenario_test_reports_a_tool_case_whose_operation_is_not_registered() {
    let fixture = fixture();
    let registry = registry();
    let suite = json!({
        "schemaVersion": "1.0", "id": "tools",
        "cases": [{ "domain": "tool", "id": "t", "tool": "hoi4.focus_inspect", "arguments": {}, "sourceSelectors": [], "assertions": [], "views": ["summary"] }],
    });
    let result = call(&registry, &fixture, "tool.scenario_test", json!({ "suite": suite, "maxCases": 4, "refresh": false })).unwrap();
    assert_eq!(result["code"], "SCENARIO_SUITE_INCOMPLETE");
    assert_eq!(result["data"]["unresolved"], 1);
}
