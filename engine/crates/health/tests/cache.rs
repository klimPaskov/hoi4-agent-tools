//! `tool.script_validate` answers the same with the cache of unchanged files as without it, also
//! after files were changed, added, deleted and renamed.
//!
//! The cache belongs to the process, so this file holds one test.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use hoi4_core::ops::{OpContext, Registry};
use hoi4_engine::source_cache;
use serde_json::{Value, json};

/// Old enough that the cache trusts a file's size and times without reading it.
const OLD: Duration = Duration::from_secs(3600);
/// Another modification time, as old enough.
const LATER: Duration = Duration::from_secs(1800);

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn docs(entries: &[(&str, &str)]) -> String {
    entries.iter().map(|(name, scope)| format!("## {name}\n\n* Supported Scopes: {scope}\n\nDocumentation for {name}.\n\n")).collect()
}

impl Fixture {
    fn write(&self, file: &str, text: &str, age: Duration) {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().expect("has a folder")).expect("folder");
        fs::write(&path, text).expect("file");
        fs::File::options().write(true).open(&path).expect("open").set_modified(SystemTime::now() - age).expect("age");
    }

    /// The small game and mod before the first change.
    fn build(&self) {
        let _ = fs::remove_dir_all(&self.root);
        let effects = docs(&[("add_power", "COUNTRY"), ("every_state", "any"), ("country_event", "any"), ("add_ideas", "COUNTRY")]);
        self.write("game/documentation/effects_documentation.md", &effects, OLD);
        self.write("game/documentation/triggers_documentation.md", &docs(&[("has_flag", "any"), ("building_count_trigger", "any")]), OLD);
        self.write("mod/descriptor.mod", "name=\"Fixture\"\n", OLD);
        self.write(
            "mod/events/a.txt",
            "add_namespace = n\n\
             news_event = {\n id = n.1\n title = n.1.t\n desc = n.1.d\n is_triggered_only = yes\n\
             option = {\n name = n.1.a\n trigger = { fort > 1 }\n every_state = { country_event = { id = n.2 } }\n add_ideas = idea_one\n }\n}\n",
            OLD,
        );
        self.write("mod/events/b.txt", "add_namespace = n\ncountry_event = { id = n.2 major = yes is_triggered_only = yes }\n", OLD);
        self.write("mod/common/ideas/i.txt", "ideas = { country = { idea_one = { } } }\n", OLD);
        self.write("mod/common/buildings/b.txt", "buildings = { fort = { } }\n", OLD);
        self.write("mod/common/scripted_localisation/s.txt", "defined_text = { name = GetHeadline text = { localization_key = headline } }\n", OLD);
        self.write("mod/localisation/english/a_l_english.yml", &localisation("plain"), OLD);
    }

    fn check(&self, path: &str) -> Value {
        let folder = |name: &str| self.root.join(name).to_string_lossy().replace('\\', "/");
        let request = json!({
            "arguments": { "workspaceId": "fixture", "path": path, "documentation": "game_doc", "bindings": [], "limit": 32 },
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
        registry.dispatch("tool.script_validate", &OpContext::new(None, None), &request, &[]).expect("registered").result.expect("answered")
    }

    /// The answers for one file after each change, from the first build on.
    fn answers(&self) -> Vec<Value> {
        self.build();
        let mut answers = vec![self.check("events/a.txt")];
        // No change.
        answers.push(self.check("events/a.txt"));
        // One file changed, in the same size: the headline now has a colour code.
        self.write("mod/localisation/english/a_l_english.yml", &localisation("\u{a7}R\u{a7}"), LATER);
        answers.push(self.check("events/a.txt"));
        // A file added: it hides the event the loop fires.
        self.write("mod/events/c.txt", "country_event = { id = n.2 hidden = yes is_triggered_only = yes }\n", OLD);
        answers.push(self.check("events/a.txt"));
        // Deleted again.
        fs::remove_file(self.root.join("mod/events/c.txt")).expect("delete");
        answers.push(self.check("events/a.txt"));
        // Renamed out of the patterns: `fort` is no longer a trigger.
        fs::rename(self.root.join("mod/common/buildings/b.txt"), self.root.join("mod/common/buildings/b.old")).expect("rename");
        answers.push(self.check("events/a.txt"));
        answers
    }
}

fn localisation(headline: &str) -> String {
    format!("\u{feff}l_english:\n n.1.t: \"[GetHeadline]\"\n headline: \"{headline}\"\n")
}

#[test]
fn the_cache_changes_no_answer() {
    let fixture = Fixture { root: std::env::temp_dir().join(format!("hoi4-health-cache-{}", std::process::id())) };
    let cache = source_cache::shared();
    cache.set_budget(64 * 1024 * 1024);
    let kept = fixture.answers();
    assert!(cache.counts().hits > 0, "the second call was served from the cache");
    cache.set_budget(0);
    let read = fixture.answers();
    for (step, (kept, read)) in kept.iter().zip(&read).enumerate() {
        assert_eq!(kept, read, "after change {step}");
    }
    // Each change shows in the answer, so an old record would have been seen.
    assert_eq!(read[0], read[1]);
    for step in [2, 3, 4, 5] {
        assert_ne!(read[step - 1], read[step], "change {step}");
    }
}
