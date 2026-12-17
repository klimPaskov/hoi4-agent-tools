//! Tests of the writer tool operations on real temporary folders: each one calls the operation
//! with the request the TypeScript server sends and reads the answer the TypeScript tool gave.
//! The folders hold no game, so these cases carry the mod-only paths; the game-backed cases are
//! the parity scripts of the packet.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use super::{character, common, country, decision, doctrine, event, idea, localisation, tech};

const KEY: &str = "5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e";
static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    root: PathBuf,
    mod_root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn fixture() -> Fixture {
    let name = format!("hoi4-writers-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::SeqCst));
    let root = std::env::temp_dir().join(name);
    let mod_root = root.join("mods").join("demo");
    fs::create_dir_all(&mod_root).unwrap();
    let state = root.join("state");
    fs::create_dir_all(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let root = hoi4_txn::paths::canonical_path(&root).unwrap();
    let mod_root = hoi4_txn::paths::canonical_path(&mod_root).unwrap();
    Fixture { root, mod_root }
}

impl Fixture {
    fn write(&self, relative: &str, text: &str) {
        let path = self.mod_root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, relative: &str) -> Option<Vec<u8>> {
        fs::read(self.mod_root.join(relative)).ok()
    }

    fn request(&self, arguments: Value) -> Value {
        let cache = self.mod_root.join(".hoi4-agent").join("cache");
        let artifacts = self.mod_root.join(".hoi4-agent").join("artifacts");
        json!({
            "arguments": arguments,
            "workspace": {
                "id": "demo",
                "name": "demo",
                "modRoot": self.mod_root.to_string_lossy(),
                "dependencyRoots": [],
                "dlcLayers": [],
                "artifactRoot": artifacts.to_string_lossy(),
                "cacheRoot": cache.to_string_lossy(),
                "writeEnabled": true,
                "workspaceIdentity": "a".repeat(64),
                "ownerIdentity": "b".repeat(64),
                "roots": [{ "kind": "mod", "path": self.mod_root.to_string_lossy(), "writable": true, "loadOrder": 0, "replacePaths": [] }],
                "rootFingerprint": "c".repeat(64),
                "serverStateRoot": self.root.join("state").to_string_lossy(),
                "journalKey": KEY,
            }
        })
    }
}

const IDEAS: &str = "ideas = {\n\tcountry = {\n\t\told_idea = {\n\t\t\tpicture = old_picture\n\t\t}\n\t}\n}\n";

fn code(result: &Value) -> &str {
    result["code"].as_str().unwrap_or_default()
}

#[test]
fn an_idea_preview_writes_nothing_and_names_the_missing_text() {
    let fixture = fixture();
    fixture.write("common/ideas/a.txt", IDEAS);
    let answer =
        idea::run(&fixture.request(json!({ "operation": "add", "id": "new_idea", "category": "country", "body": "picture = new_picture", "apply": false })))
            .unwrap();
    assert_eq!(code(&answer), "IDEA_WRITE_PREVIEW");
    assert_eq!(answer["status"], "ok");
    assert_eq!(answer["data"]["applied"], false);
    assert!(answer["data"]["diff"].as_str().unwrap().contains("+\t\tnew_idea = {"));
    assert_eq!(answer["proposedFiles"], json!(["common/ideas/a.txt"]));
    assert_eq!(fixture.read("common/ideas/a.txt").unwrap(), IDEAS.as_bytes());
    let warnings: Vec<&str> = answer["diagnostics"].as_array().unwrap().iter().filter_map(|entry| entry["code"].as_str()).collect();
    assert!(warnings.contains(&"IDEA_WRITE_LOCALISATION_MISSING"), "{warnings:?}");
}

#[test]
fn an_idea_apply_writes_through_the_rewrite_and_answers_the_checks() {
    let fixture = fixture();
    fixture.write("common/ideas/a.txt", IDEAS);
    let answer =
        idea::run(&fixture.request(json!({ "operation": "add", "id": "new_idea", "category": "country", "body": "picture = new_picture", "apply": true })))
            .unwrap();
    assert_eq!(code(&answer), "IDEA_WRITE_APPLIED", "{answer}");
    assert_eq!(answer["data"]["applied"], true);
    assert_eq!(answer["changedFiles"], json!(["common/ideas/a.txt"]));
    let checks: Vec<&str> = answer["validation"]["checks"].as_array().unwrap().iter().filter_map(|check| check["id"].as_str()).collect();
    assert_eq!(checks, vec!["idea-proposed-bytes-match", "post-write-shared-index"]);
    assert_eq!(answer["artifacts"].as_array().unwrap().len(), 2);
    let written = String::from_utf8(fixture.read("common/ideas/a.txt").unwrap()).unwrap();
    assert!(written.contains("new_idea = {") && written.contains("old_idea = {"), "{written}");
}

#[test]
fn an_idea_that_exists_is_refused_with_the_typescript_code() {
    let fixture = fixture();
    fixture.write("common/ideas/a.txt", IDEAS);
    let refused =
        idea::run(&fixture.request(json!({ "operation": "add", "id": "old_idea", "category": "country", "body": "picture = x", "apply": true }))).unwrap_err();
    assert_eq!(refused.code, "IDEA_WRITE_DUPLICATE_ID");
    assert_eq!(fixture.read("common/ideas/a.txt").unwrap(), IDEAS.as_bytes());
}

#[test]
fn a_body_that_does_not_parse_is_refused_and_nothing_is_written() {
    let fixture = fixture();
    fixture.write("common/ideas/a.txt", IDEAS);
    let outcome = idea::run(&fixture.request(json!({ "operation": "add", "id": "bad_idea", "category": "country", "body": "picture = { { }", "apply": true })));
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(fixture.read("common/ideas/a.txt").unwrap(), IDEAS.as_bytes());
}

#[test]
fn a_decision_add_creates_the_file_the_caller_names() {
    let fixture = fixture();
    fixture.write("common/decisions/categories/c.txt", "my_category = {\n\ticon = x\n}\n");
    let answer = decision::run(&fixture.request(json!({
        "operation": "add", "id": "my_decision", "category": "my_category", "body": "icon = generic\ncost = 5",
        "file": "common/decisions/new.txt", "createFile": true, "apply": true
    })))
    .unwrap();
    assert_eq!(code(&answer), "DECISION_WRITE_APPLIED", "{answer}");
    assert!(fixture.read("common/decisions/new.txt").is_some());
}

#[test]
fn a_localisation_add_creates_a_bom_file_and_a_second_add_changes_nothing() {
    let fixture = fixture();
    let first = localisation::run(&fixture.request(json!({ "mode": "add", "entries": [{ "key": "HELLO", "text": "Hello \"you\"" }], "apply": true }))).unwrap();
    assert_eq!(code(&first), "LOCALISATION_CHANGES_APPLIED", "{first}");
    let path = first["changedFiles"][0].as_str().unwrap().to_owned();
    let bytes = fixture.read(&path).unwrap();
    assert!(bytes.starts_with(&[0xef, 0xbb, 0xbf]));
    assert_eq!(String::from_utf8(bytes[3..].to_vec()).unwrap(), "l_english:\n HELLO: \"Hello \\\"you\\\"\"\n");
    let second =
        localisation::run(&fixture.request(json!({ "mode": "add", "entries": [{ "key": "HELLO", "text": "Hello \"you\"" }], "apply": true }))).unwrap();
    assert_eq!(code(&second), "LOCALISATION_CHANGES_UNCHANGED");
    assert_eq!(second["data"]["applied"], false);
    assert_eq!(second["data"]["counts"]["keysSkipped"], 1);
}

#[test]
fn a_localisation_preview_with_nothing_to_change_says_so() {
    let fixture = fixture();
    let answer = localisation::run(&fixture.request(json!({ "mode": "fix", "fixes": ["bom"], "apply": false }))).unwrap();
    assert_eq!(code(&answer), "LOCALISATION_NOTHING_TO_CHANGE");
}

#[test]
fn a_localisation_path_outside_the_folder_is_refused() {
    let fixture = fixture();
    let refused = localisation::run(
        &fixture.request(json!({ "mode": "add", "entries": [{ "key": "A", "text": "a" }], "file": "common/x_l_english.yml", "apply": false })),
    )
    .unwrap_err();
    assert_eq!(refused.code, "LOCALISATION_PATH_INVALID");
}

#[test]
fn localisation_fix_adds_the_missing_bom_and_repairs_a_closing_quote() {
    let fixture = fixture();
    fixture.write("localisation/english/a_l_english.yml", "l_english:\n GOOD: \"fine\"\n BAD: \"open\n");
    let answer = localisation::run(&fixture.request(json!({ "mode": "fix", "fixes": ["bom", "quotes"], "apply": true }))).unwrap();
    assert_eq!(code(&answer), "LOCALISATION_CHANGES_APPLIED", "{answer}");
    assert_eq!(answer["data"]["counts"]["bomsAdded"], 1);
    assert_eq!(answer["data"]["counts"]["quotesFixed"], 1);
    let bytes = fixture.read("localisation/english/a_l_english.yml").unwrap();
    assert_eq!(String::from_utf8(bytes[3..].to_vec()).unwrap(), "l_english:\n GOOD: \"fine\"\n BAD: \"open\"\n");
}

#[test]
fn an_event_add_declares_its_namespace_in_a_new_file() {
    let fixture = fixture();
    let answer = event::run(&fixture.request(json!({
        "operation": "add", "id": "demo.1", "kind": "country_event", "body": "title = demo.1.t\ndesc = demo.1.d\noption = { name = demo.1.a }",
        "file": "events/demo.txt", "createFile": true, "createNamespace": true, "apply": true
    })))
    .unwrap();
    assert_eq!(code(&answer), "EVENT_WRITE_APPLIED", "{answer}");
    let written = String::from_utf8(fixture.read("events/demo.txt").unwrap()).unwrap();
    assert!(written.contains("add_namespace = demo") && written.contains("country_event = {"), "{written}");
}

#[test]
fn a_tech_add_in_a_new_file_warns_about_the_missing_text() {
    let fixture = fixture();
    let answer = tech::run(&fixture.request(json!({
        "operation": "add", "id": "demo_tech", "body": "research_cost = 1\nstart_year = 1936\nfolder = { name = infantry_folder position = { x = 0 y = 0 } }",
        "file": "common/technologies/demo.txt", "createFile": true, "apply": false
    })))
    .unwrap();
    assert_eq!(code(&answer), "TECH_WRITE_PREVIEW", "{answer}");
    let codes: Vec<&str> = answer["diagnostics"].as_array().unwrap().iter().filter_map(|entry| entry["code"].as_str()).collect();
    assert!(codes.contains(&"TECH_WRITE_LOCALISATION_MISSING"), "{codes:?}");
}

#[test]
fn a_character_and_a_doctrine_and_a_common_write_refuse_a_request_without_a_target() {
    let fixture = fixture();
    let character = character::run(&fixture.request(json!({ "operation": "remove", "id": "NONE_x", "apply": false }))).unwrap_err();
    assert!(character.code.starts_with("CHARACTER_WRITE_"), "{}", character.code);
    let doctrine = doctrine::run(&fixture.request(json!({ "operation": "remove", "id": "none", "apply": false }))).unwrap_err();
    assert!(doctrine.code.starts_with("DOCTRINE_WRITE_"), "{}", doctrine.code);
    let common = common::run(&fixture.request(json!({ "kind": "bop", "operation": "remove", "id": "none", "apply": false }))).unwrap_err();
    assert_eq!(common.code, "COMMON_WRITE_NOT_FOUND");
}

#[test]
fn a_country_remove_of_an_unknown_tag_is_refused() {
    let fixture = fixture();
    let refused = country::run(&fixture.request(json!({ "operation": "remove", "tag": "XYZ", "apply": false }))).unwrap_err();
    assert_eq!(refused.code, "COUNTRY_WRITE_TAG_NOT_FOUND");
}

#[test]
fn a_request_without_the_binding_is_refused_on_apply_only() {
    let fixture = fixture();
    fixture.write("common/ideas/a.txt", IDEAS);
    let mut request = fixture.request(json!({ "operation": "add", "id": "n", "category": "country", "body": "picture = p", "apply": true }));
    request["workspace"].as_object_mut().unwrap().remove("journalKey");
    let refused = idea::run(&request).unwrap_err();
    assert_eq!(refused.code, "ENGINE_UNAVAILABLE");
    assert_eq!(fixture.read("common/ideas/a.txt").unwrap(), IDEAS.as_bytes());
    let mut preview = fixture.request(json!({ "operation": "add", "id": "n", "category": "country", "body": "picture = p", "apply": false }));
    preview["workspace"].as_object_mut().unwrap().remove("journalKey");
    assert!(idea::run(&preview).is_ok());
}
