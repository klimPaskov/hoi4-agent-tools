//! The symbol index with records kept between calls answers like one that reads every file: after
//! edits of the same size in the same moment, older time stamps, removed and renamed files, another
//! base game or load order, and with two calls at once. A stale record is worse than a slow call.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use hoi4_engine::source_cache;
use hoi4_engine::symbol_index::{Limits, Patterns, Root, RootKind, SymbolIndex};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        let path = std::env::temp_dir().join(format!("hoi4-kept-records-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Folder(path)
    }

    fn write(&self, relative: &str, text: &str, age: Option<Duration>) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        if let Some(age) = age {
            File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - age).unwrap();
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn root(kind: RootKind, path: &Path, load_order: i64) -> Root {
    Root { kind, path: path.to_path_buf(), load_order, label: None, replace_paths: Vec::new() }
}

/// Every definition with what the merge decides about it.
fn index(roots: &[Root]) -> Vec<String> {
    let patterns = Patterns::compile(&["common/**/*.txt".to_string()]).unwrap();
    let index = SymbolIndex::build(roots.to_vec(), &patterns, Limits::default()).unwrap();
    index.symbols.iter().map(|s| format!("{} {} {} {} {}", s.kind.as_str(), s.id, index.path(s), s.overridden, s.active)).collect()
}

fn effect(name: &str) -> String {
    format!("{name} = {{ add_political_power = 1 }}\n")
}

/// What happens, the change on disk, and the roots of the calls after it.
type Step<'a> = (&'static str, Box<dyn Fn() + 'a>, Vec<Root>);

const OLD: Option<Duration> = Some(Duration::from_secs(7200));
const FILE: &str = "mod/common/scripted_effects/a.txt";

#[test]
fn kept_records_never_change_an_answer() {
    let folder = Folder::new();
    folder.write(FILE, &effect("first"), OLD);
    folder.write("mod/common/scripted_effects/b.txt", &effect("second"), OLD);
    folder.write("game/common/scripted_effects/g.txt", &effect("first"), OLD);
    folder.write("other/common/scripted_effects/g.txt", &effect("elsewhere"), OLD);
    let game = root(RootKind::Game, &folder.0.join("game"), 0);
    let other = root(RootKind::Game, &folder.0.join("other"), 0);
    let own = root(RootKind::Mod, &folder.0.join("mod"), 10);
    let before_game = root(RootKind::Dependency, &folder.0.join("mod"), -1);
    let cache = source_cache::shared();

    let roots = [game.clone(), own.clone()];
    let fresh = |roots: &[Root]| {
        // A budget of 0 drops everything and reads every file.
        cache.set_budget(0);
        index(roots)
    };
    // Each step changes the files or the roots.
    let steps: Vec<Step<'_>> = vec![
        ("same size, written just now", Box::new(|| folder.write(FILE, &effect("fir5t"), None)), roots.to_vec()),
        ("same size again in the same moment", Box::new(|| folder.write(FILE, &effect("fir6t"), None)), roots.to_vec()),
        ("replaced by an older file", Box::new(|| folder.write(FILE, &effect("fir7t"), Some(Duration::from_secs(90_000)))), roots.to_vec()),
        ("deleted", Box::new(|| fs::remove_file(folder.0.join("mod/common/scripted_effects/b.txt")).unwrap()), roots.to_vec()),
        (
            "renamed over another file",
            Box::new(|| {
                folder.write("mod/common/scripted_effects/new.tmp", &effect("fir8t"), OLD);
                fs::rename(folder.0.join("mod/common/scripted_effects/new.tmp"), folder.0.join(FILE)).unwrap();
            }),
            roots.to_vec(),
        ),
        ("another base game", Box::new(|| {}), vec![other, own.clone()]),
        ("another load order", Box::new(|| {}), vec![before_game, game.clone()]),
        ("without the mod", Box::new(|| {}), vec![game.clone()]),
    ];
    for (name, change, roots) in &steps {
        // Keep the state before the change, change it, and ask twice.
        cache.set_budget(64 * 1024 * 1024);
        index(roots);
        change();
        cache.begin_request();
        let first = index(roots);
        cache.begin_request();
        let second = index(roots);
        let expected = fresh(roots);
        assert_eq!(first, expected, "{name}: the first call after it");
        assert_eq!(second, expected, "{name}: the call after that");
    }

    // Two calls at once, with an empty cache, give the same answer.
    let expected = fresh(&roots);
    cache.set_budget(64 * 1024 * 1024);
    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..4).map(|_| scope.spawn(|| index(&roots))).collect();
        for call in calls {
            assert_eq!(call.join().unwrap(), expected);
        }
    });
}
