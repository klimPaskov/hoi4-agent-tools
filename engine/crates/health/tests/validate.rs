//! `tool.script_validate` and `tool.explain_error` on a small game and mod written for each test.

use std::fs;
use std::path::PathBuf;

use hoi4_core::ops::{OpContext, Registry};
use serde_json::{Value, json};

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn docs(entries: &[(&str, &str)]) -> String {
    entries
        .iter()
        .map(|(name, scope)| format!("## {name}\n\n* Supported Scopes: {scope}\n* Supported Targets: none\n\nDocumentation for {name}.\n\n"))
        .collect()
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("hoi4-health-{name}-{}", std::process::id()));
        let fixture = Fixture { root };
        fixture.write(
            "game/documentation/effects_documentation.md",
            &docs(&[
                ("add_power", "COUNTRY"),
                ("add_population", "STATE"),
                ("if", "any"),
                ("every_state", "any"),
                ("set_variable", "any"),
                ("add_ideas", "COUNTRY"),
                ("set_country_flag", "COUNTRY"),
                ("create_unit", "any"),
            ]),
        );
        fixture.write(
            "game/documentation/triggers_documentation.md",
            &docs(&[("has_flag", "COUNTRY"), ("is_core", "STATE"), ("and", "any"), ("not", "any"), ("or", "any")]),
        );
        fixture.write("mod/descriptor.mod", "name=\"Fixture\"\n");
        fixture
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().expect("has a folder")).expect("folder");
        fs::write(path, text).expect("file");
    }

    fn call(&self, tool: &str, arguments: Value) -> Result<Value, Value> {
        let folder = |name: &str| self.root.join(name).to_string_lossy().replace('\\', "/");
        let request = json!({
            "arguments": arguments,
            "config": {},
            "workspace": {
                "id": "fixture", "name": "Fixture", "modRoot": folder("mod"), "gameRoot": folder("game"),
                "artifactRoot": folder("artifacts"), "cacheRoot": folder("cache"), "writeEnabled": false,
                "workspaceIdentity": "i", "ownerIdentity": "o", "dependencyRoots": [], "dlcLayers": [],
                "roots": [
                    { "kind": "game", "path": folder("game"), "loadOrder": 0 },
                    { "kind": "mod", "path": folder("mod"), "loadOrder": 1 },
                ],
            },
        });
        let mut registry = Registry::new();
        hoi4_health::register(&mut registry);
        registry.dispatch(tool, &OpContext::new(None, None), &request, &[]).expect("registered").result
    }

    /// The `data` of a snippet check, an effect in a country unless `options` says otherwise.
    fn check(&self, source: &str, options: Value) -> Value {
        let mut arguments = json!({ "workspaceId": "fixture", "source": source, "kind": "effect", "scope": "country", "documentation": "game_doc", "bindings": [], "limit": 32 });
        for (key, value) in options.as_object().expect("an object") {
            arguments[key] = value.clone();
        }
        self.call("tool.script_validate", arguments).expect("answered")["data"].clone()
    }
}

/// The codes of the errors and warnings.
fn problems(data: &Value) -> Vec<String> {
    let list = data["findings"].as_array().expect("findings");
    list.iter().filter(|f| f["status"] == "error" || f["status"] == "warning").map(|f| f["code"].as_str().unwrap_or("").to_string()).collect()
}

#[test]
fn checks_command_kinds_scopes_links_and_control_blocks() {
    let fixture = Fixture::new("kinds");
    let none = json!({});
    assert_eq!(fixture.check("add_power = 2", none.clone())["valid"], true);
    assert_eq!(problems(&fixture.check("add_power = 2", json!({ "scope": "state" }))), ["SCRIPT_COMMAND_WRONG_SCOPE"]);
    assert_eq!(problems(&fixture.check("has_flag = x", none.clone())), ["SCRIPT_COMMAND_WRONG_KIND"]);
    let nested = fixture.check("if = { limit = { AND = { has_flag = x } } every_state = { limit = { is_core = yes } add_population = 5 } }", none.clone());
    assert_eq!((nested["valid"].clone(), nested["checkedCommands"].clone()), (json!(true), json!(6)));
    let block = fixture.check("set_variable = { value = 5 }", none.clone());
    assert_eq!((block["valid"].clone(), block["argumentBlocksUnchecked"].clone()), (Value::Null, json!(1)));
    assert_eq!(fixture.check("12 = { add_population = 5 PREV = { add_power = 2 } ROOT = { add_power = 1 } }", none.clone())["valid"], true);
    assert_eq!(fixture.check("capital_scope = { add_population = 1 OWNER = { add_power = 1 } }", none.clone())["checkedCommands"], 4);
    assert_eq!(problems(&fixture.check("capital_scope = { faction_leader = { add_power = 1 } }", none.clone())), ["SCRIPT_SCOPE_LINK_WRONG_SCOPE"]);
    let link = fixture.check("owner = GER", json!({ "kind": "trigger", "scope": "state" }));
    assert_eq!(
        (link["findings"][0]["code"].clone(), link["findings"][0]["suggestions"].clone()),
        (json!("SCRIPT_SCOPE_LINK_AS_TRIGGER"), json!(["is_owned_by"]))
    );
    for broken in ["if = {", "if = yes", "every_state = yes", "log = \"never closed"] {
        assert_eq!(fixture.check(broken, none.clone())["valid"], false, "{broken}");
    }
    let close = fixture.check("add_powre = 1 custom_helper = yes", none.clone());
    assert_eq!(close["unresolvedCount"], 2);
    assert!(close["findings"][0]["message"].as_str().is_some_and(|m| m.contains("Did you mean add_power")));
}

#[test]
fn bounds_the_reply_and_refuses_what_it_cannot_take() {
    let fixture = Fixture::new("bounds");
    let cut = fixture.check("add_power = 1 add_population = 1", json!({ "limit": 1 }));
    assert_eq!((cut["findings"][0]["code"].clone(), cut["omittedFindings"].clone()), (json!("SCRIPT_COMMAND_WRONG_SCOPE"), json!(1)));
    let large = fixture.check(&"add_power = 1\n".repeat(300), json!({}));
    assert_eq!((large["truncated"].clone(), large["checkedCommands"].clone()), (json!(true), json!(256)));
    let code = |arguments: Value| fixture.call("tool.script_validate", arguments).expect_err("refused")["code"].clone();
    assert_eq!(code(json!({ "source": "é".repeat(40_000), "scope": "country" })), "SCRIPT_SOURCE_TOO_LARGE");
    assert_eq!(code(json!({ "source": "add_power = 1", "scope": "country", "bindings": [{ "name": "ROOT", "scope": "state" }] })), "SCRIPT_BINDING_RESERVED");
}

#[test]
fn names_ids_nothing_defines() {
    let fixture = Fixture::new("ids");
    fixture.write("mod/common/ideas/a.txt", "ideas = { country = { GER_mefo_bills_1 = { } } }\n");
    let data = fixture.check("add_ideas = { GER_mefo_bills_1 no_idea } add_ideas = ger_MEFO_bills_1 add_ideas = $idea$", json!({}));
    let unknown: Vec<&Value> = data["findings"].as_array().expect("findings").iter().filter(|f| f["code"] == "SCRIPT_ARGUMENT_UNKNOWN_ID").collect();
    assert_eq!(unknown.len(), 1);
    assert!(unknown[0]["message"].as_str().is_some_and(|m| m.starts_with("add_ideas names idea no_idea, which")));
    assert_eq!(data["parametersChecked"], true);
}

#[test]
fn names_the_extender_and_measured_rules_in_a_snippet() {
    let fixture = Fixture::new("hse");
    let codes = |source: &str, options: Value| problems(&fixture.check(source, options));
    assert_eq!(codes("hse_present = yes", json!({ "kind": "trigger" })), ["SCRIPT_HSE_STUB_MISSING"]);
    assert_eq!(codes("hse_feature_mapp = yes", json!({ "kind": "trigger" })), ["SCRIPT_HSE_UNKNOWN_NAME"]);
    assert_eq!(codes("set_country_flag = hse_demo_told", json!({})), ["SCRIPT_HSE_UNKNOWN_NAME"]);
    assert_eq!(codes("set_country_flag = hse_closed", json!({})), ["SCRIPT_HSE_FLAG_SCOPE"]);
    assert!(codes("set_country_flag = hse_battle_win", json!({})).is_empty());
    assert_eq!(codes("create_unit = { owner = ROOT }", json!({})), ["SCRIPT_CREATE_UNIT_IN_COUNTRY"]);
    assert!(codes("create_unit = { owner = ROOT }", json!({ "scope": "state" })).is_empty());
}

#[test]
fn checks_extender_on_actions_against_their_scopes() {
    let fixture = Fixture::new("from");
    fixture.write(
        "mod/common/on_actions/a.txt",
        "on_actions = {\n  hse_on_province_captured = { effect = { add_population = 1 FROM = { add_population = 1 } FROM.FROM = { add_population = 1 } } }\n  hse_on_technology_finished = { effect = { add_power = 1 FROM = { add_power = 1 } } }\n}\n",
    );
    let data = fixture.call("tool.script_validate", json!({ "path": "common/on_actions/a.txt", "limit": 32 })).expect("answered")["data"].clone();
    let found: Vec<(&str, u64)> = data["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|f| f["code"].as_str().is_some_and(|c| c.starts_with("SCRIPT_")))
        .map(|f| (f["code"].as_str().unwrap_or(""), f["line"].as_u64().unwrap_or(0)))
        .collect();
    assert_eq!(found, [("SCRIPT_COMMAND_WRONG_SCOPE", 2), ("SCRIPT_COMMAND_WRONG_SCOPE", 2), ("SCRIPT_HSE_FROM_UNSET", 3)]);
}

#[test]
fn explains_log_lines_with_the_place_and_the_closest_name() {
    let fixture = Fixture::new("explain");
    fixture.write("game/documentation/triggers_documentation.md", &docs(&[("has_stability", "COUNTRY"), ("has_war", "COUNTRY")]));
    fixture.write("mod/events/my_events.txt", "namespace = my\ncountry_event = {\n  id = my.1\n  trigger = {\n    stability > 0.5\n  }\n}\n");
    let explain = |arguments: Value| fixture.call("tool.explain_error", arguments).expect("answered")["data"].clone();
    let data = explain(json!({ "line": "[18:03:16][no_game_date]: Invalid trigger 'stability' in events/my_events.txt line : 5" }));
    let first = &data["explanations"][0];
    assert_eq!((first["id"].as_str(), first["subject"].as_str(), data["explained"].as_u64()), (Some("invalid_trigger"), Some("stability"), Some(1)));
    assert_eq!(first["suggestions"], json!(["has_stability"]));
    assert_eq!((first["source"]["line"].clone(), first["source"]["layer"].clone()), (json!(5), json!("mod")));
    assert_eq!(first["source"]["excerpt"].as_array().map(Vec::len), Some(5));
    let two = explain(json!({ "lines": ["Event is triggered only, but does not have a 1 base-factor", "Something no entry describes"] }));
    assert_eq!((two["explanations"][0]["matched"].as_str(), two["explanations"][1]["matched"].as_str()), (Some("catalogue"), Some("category")));
    let wrapped = explain(
        json!({ "line": "[18:03:16][no_game_date]: Error: \"Collection game:scope must define a name: game:scope, near line: 11 Unknown trigger-type: operators, near line: 12\" in file: \"common/decisions/a.txt\" near line: 14" }),
    );
    assert_eq!(wrapped["explanations"].as_array().map(Vec::len), Some(2));
}
