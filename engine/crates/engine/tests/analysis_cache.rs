//! The whole-mod check with facts kept between calls finds what one that reads every file finds:
//! after no change, an edit, an added, a deleted and a renamed file.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use hoi4_engine::analysis::Analysis;
use hoi4_engine::source_cache;
use hoi4_engine::vocab::Vocabulary;
use hoi4_engine::workspace::{Workspace, WorkspaceOptions};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        let path = std::env::temp_dir().join(format!("hoi4-kept-analysis-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Folder(path)
    }

    /// Writes a file old enough for the cache to trust its time stamp.
    fn write(&self, relative: &str, text: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(7200)).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Everything a tool answers from, and the number of findings.
fn check(folder: &Path) -> (String, usize) {
    let game = folder.join("game");
    let options = WorkspaceOptions { game: Some(game.clone()), include_dlc: true, dependencies: Vec::new(), target: Some(folder.join("mod")) };
    let analysis = Analysis::run(Workspace::load(&options), Vocabulary::from_game(&game));
    let answer = serde_json::to_string(&(&analysis.findings, &analysis.coverage, &analysis.overrides, analysis.verdict())).unwrap();
    (answer, analysis.findings.len())
}

const EVENT: &str = "mod/events/b.txt";

fn event(effect: &str) -> String {
    format!(
        "add_namespace = t\ncountry_event = {{ id = t.1 title = t.1.t is_triggered_only = yes option = {{ name = t.1.a {effect} = yes set_country_flag = seen }} }}\n"
    )
}

#[test]
fn kept_facts_never_change_a_finding() {
    let folder = Folder::new();
    folder.write("game/documentation/effects_documentation.md", "## add_political_power\n\n## set_country_flag\n");
    folder.write("game/documentation/triggers_documentation.md", "## has_country_flag\n");
    folder.write("game/common/scripted_effects/v.txt", "vanilla_effect = { add_political_power = 1 }\n");
    folder.write("mod/descriptor.mod", "name=\"Test\"\n");
    // Replaces the game's file without its effect, so a call of it breaks.
    folder.write("mod/common/scripted_effects/v.txt", "mod_effect = { add_political_power = 2 }\n");
    folder.write("mod/localisation/english/t_l_english.yml", "\u{feff}l_english:\n t.1.t:0 \"T\"\n");
    folder.write(EVENT, &event("vanilla_effect"));
    let cache = source_cache::shared();
    let at = |name: &str| folder.0.join(name);

    let steps: [(&str, &dyn Fn()); 5] = [
        ("no change", &|| {}),
        ("a changed file", &|| folder.write(EVENT, &event("missing_effect"))),
        // Sorts before the others, so every later file gets another number.
        ("an added file", &|| folder.write("mod/common/scripted_effects/a.txt", "added = { nonsense = yes }\n")),
        ("a deleted file", &|| fs::remove_file(at("mod/common/scripted_effects/a.txt")).unwrap()),
        ("a renamed file", &|| fs::rename(at(EVENT), at("mod/events/c.txt")).unwrap()),
    ];
    for (name, change) in steps {
        cache.set_budget(64 * 1024 * 1024);
        check(&folder.0);
        change();
        cache.begin_request();
        let first = check(&folder.0);
        let before = cache.counts().hits;
        cache.begin_request();
        let second = check(&folder.0);
        assert!(cache.counts().hits > before, "{name}: nothing was kept");
        // A budget of 0 drops everything and reads every file.
        cache.set_budget(0);
        let expected = check(&folder.0);
        assert!(expected.1 > 0, "{name}: nothing to compare");
        assert_eq!(first, expected, "{name}: the first call after it");
        assert_eq!(second, expected, "{name}: the call after that");
    }
}
