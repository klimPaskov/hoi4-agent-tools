//! Rules of `tests/unit/scanner-*.test.ts`, `file-glob.test.ts`, `workspace-security.test.ts`
//! and the scan cache of `CoreEngine`, ported to the Rust snapshot on synthetic workspaces.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::json;

use super::*;

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A fresh folder for one test.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        let dir = std::env::temp_dir().join(format!("hoi4-snapshot-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(scanner::canonical(&dir).map(PathBuf::from).unwrap())
    }

    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn dir(&self, relative: &str) -> String {
        let path = self.0.join(relative);
        fs::create_dir_all(&path).unwrap();
        scanner::canonical(&path).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn workspace(id: &str, roots: serde_json::Value) -> ToolWorkspace {
    serde_json::from_value(json!({
        "id": id, "name": id, "modRoot": "/m", "artifactRoot": "/a", "cacheRoot": "/c",
        "writeEnabled": true, "workspaceIdentity": format!("identity-{id}"), "ownerIdentity": "o",
        "roots": roots,
    }))
    .unwrap()
}

fn patterns(list: &[&str]) -> ScanOptions {
    ScanOptions { patterns: Some(list.iter().map(|s| s.to_string()).collect()), ..ScanOptions::default() }
}

fn displays(snapshot: &FileScanSnapshot) -> Vec<String> {
    snapshot.files.iter().map(|f| f.display_path.clone()).collect()
}

#[test]
fn files_of_every_root_come_in_load_order_with_shadowing() {
    let scratch = Scratch::new();
    scratch.write("game/common/ideas/a.txt", "ideas = { country = { g = { } } }\n");
    scratch.write("game/common/ideas/shared.txt", "ideas = { country = { s = { } } }\n");
    scratch.write("mod/common/ideas/Shared.txt", "ideas = { country = { s = { } } }\n");
    scratch.write("mod/common/ideas/sub/b.txt", "ideas = { country = { b = { } } }\n");
    scratch.write("mod/common/ideas/.hidden.txt", "x = 1\n");
    scratch.write("mod/common/ideas/.hoi4-agent/c.txt", "x = 1\n");
    scratch.write("mod/common/ideas/notes.md", "x\n");
    let ws = workspace(
        "files-order",
        json!([
            { "kind": "mod", "path": scratch.dir("mod"), "writable": true, "loadOrder": 1, "replacePaths": [] },
            { "kind": "game", "path": scratch.dir("game"), "writable": false, "loadOrder": 0, "replacePaths": [] },
            { "kind": "artifact", "path": scratch.dir("artifact"), "writable": true, "loadOrder": 2, "replacePaths": [] },
        ]),
    );
    let snapshot = scan_files(&ws, &patterns(&["common/ideas/**/*.txt"])).unwrap();
    assert_eq!(displays(&snapshot), ["game:common/ideas/a.txt", "game:common/ideas/shared.txt", "mod:common/ideas/Shared.txt", "mod:common/ideas/sub/b.txt"]);
    let shared = &snapshot.files[1];
    assert_eq!(shared.shadowed_by.as_deref(), Some("mod:common/ideas/Shared.txt"));
    assert!(snapshot.files[2].shadowed_by.is_none());
    assert_eq!(snapshot.files[0].sha256, sha256_hex(b"ideas = { country = { g = { } } }\n"));
    assert_eq!(snapshot.files[0].bytes, b"ideas = { country = { g = { } } }\n");
    let separator = if cfg!(windows) { "\\" } else { "/" };
    assert!(snapshot.files[3].absolute_path.ends_with(&format!("mod{separator}common{separator}ideas{separator}sub{separator}b.txt")));
}

#[test]
fn replace_paths_hide_earlier_roots_but_never_the_mod() {
    let scratch = Scratch::new();
    scratch.write("game/events/a.txt", "x = 1\n");
    scratch.write("game/events/sub/b.txt", "x = 1\n");
    scratch.write("game/events_other/c.txt", "x = 1\n");
    scratch.write("mod/events/m.txt", "x = 1\n");
    let ws = workspace(
        "replace",
        json!([
            { "kind": "game", "path": scratch.dir("game"), "loadOrder": 0, "replacePaths": [] },
            { "kind": "mod", "path": scratch.dir("mod"), "loadOrder": 1, "replacePaths": ["events/"] },
        ]),
    );
    let snapshot = scan_files(&ws, &patterns(&["events/**/*.txt", "events_other/**/*.txt"])).unwrap();
    assert_eq!(displays(&snapshot), ["game:events_other/c.txt", "mod:events/m.txt"]);
}

#[test]
fn literal_patterns_escapes_and_root_kind_filters() {
    let scratch = Scratch::new();
    scratch.write("mod/common/combat_tactics.txt", "x = 1\n");
    scratch.write("mod/gfx/a (1).gfx", "x = 1\n");
    scratch.write("game/common/combat_tactics.txt", "x = 1\n");
    let ws = workspace(
        "literal",
        json!([
            { "kind": "game", "path": scratch.dir("game"), "loadOrder": 0, "replacePaths": [] },
            { "kind": "mod", "path": scratch.dir("mod"), "loadOrder": 1, "replacePaths": [] },
        ]),
    );
    let options = ScanOptions { root_kinds: Some(vec![RootKind::Mod]), ..patterns(&["common/combat_tactics.txt", "gfx/a \\(1\\).gfx", "missing/x.txt"]) };
    let snapshot = scan_files(&ws, &options).unwrap();
    assert_eq!(displays(&snapshot), ["mod:common/combat_tactics.txt", "mod:gfx/a (1).gfx"]);
}

#[test]
fn traversal_and_absolute_patterns_are_refused() {
    let scratch = Scratch::new();
    let ws = workspace("escape", json!([{ "kind": "mod", "path": scratch.dir("mod"), "loadOrder": 1, "replacePaths": [] }]));
    for pattern in ["../x/*.txt", "/etc/*", "C:/Windows/*.ini", "a/../../b.txt"] {
        let error = scan_files(&ws, &patterns(&[pattern])).unwrap_err();
        assert_eq!(error.code, "SCAN_PATTERN_ESCAPE", "{pattern}");
    }
}

#[test]
fn limits_above_the_server_ceiling_and_past_the_request_are_refused() {
    let scratch = Scratch::new();
    scratch.write("mod/events/a.txt", "x = 1\n");
    scratch.write("mod/events/b.txt", "x = 1\n");
    let ws = workspace("limits", json!([{ "kind": "mod", "path": scratch.dir("mod"), "loadOrder": 1, "replacePaths": [] }]));
    let over = ScanOptions { max_files: Some(10_000_000), ..patterns(&["events/*.txt"]) };
    assert_eq!(scan_files(&ws, &over).unwrap_err().code, "SCAN_LIMIT_EXCEEDS_POLICY");
    let zero = ScanOptions { max_bytes: Some(0), ..patterns(&["events/*.txt"]) };
    assert_eq!(scan_files(&ws, &zero).unwrap_err().code, "SCAN_LIMIT_EXCEEDS_POLICY");
    let files = ScanOptions { max_files: Some(1), ..patterns(&["events/*.txt"]) };
    assert_eq!(scan_files(&ws, &files).unwrap_err().code, "SCAN_FILE_LIMIT");
    let bytes = ScanOptions { max_bytes: Some(8), ..patterns(&["events/*.txt"]) };
    assert_eq!(scan_files(&ws, &bytes).unwrap_err().code, "SCAN_BYTE_LIMIT");
}

#[test]
fn missing_roots_are_refused() {
    let ws: ToolWorkspace = serde_json::from_value(json!({
        "id": "w", "name": "w", "modRoot": "/m", "artifactRoot": "/a", "cacheRoot": "/c",
        "writeEnabled": true, "workspaceIdentity": "i", "ownerIdentity": "o"
    }))
    .unwrap();
    assert_eq!(scan_files(&ws, &ScanOptions::default()).unwrap_err().code, "WORKSPACE_ROOTS_MISSING");
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) -> bool {
    std::os::unix::fs::symlink(target, at).is_ok()
}

#[cfg(windows)]
fn link(target: &Path, at: &Path) -> bool {
    // A junction needs no privilege, unlike a symbolic link.
    std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(target).output().is_ok_and(|o| o.status.success())
}

#[test]
fn links_out_of_the_root_are_never_followed() {
    let scratch = Scratch::new();
    scratch.write("outside/secret.txt", "ideas = { country = { s = { } } }\n");
    scratch.write("mod/common/ideas/own.txt", "ideas = { country = { o = { } } }\n");
    let outside = scratch.0.join("outside");
    if !link(&outside, &scratch.0.join("mod/common/ideas/linked")) || !link(&outside, &scratch.0.join("mod/events")) {
        eprintln!("links cannot be made here; the rule keeps its TypeScript test");
        return;
    }
    let ws = workspace("links", json!([{ "kind": "mod", "path": scratch.dir("mod"), "loadOrder": 1, "replacePaths": [] }]));
    let (snapshot, skipped) = scan_files_with_links(&ws, &patterns(&["common/ideas/**/*.txt", "events/*.txt", "events/secret.txt"])).unwrap();
    assert_eq!(displays(&snapshot), ["mod:common/ideas/own.txt"]);
    let skipped: Vec<&str> = skipped.iter().map(|l| l.relative_path.as_str()).collect();
    assert!(skipped.contains(&"common/ideas/linked"), "{skipped:?}");
    assert!(skipped.contains(&"events"), "{skipped:?}");
}

#[test]
fn an_unchanged_scan_reuses_its_snapshot_and_invalidate_starts_a_new_generation() {
    let scratch = Scratch::new();
    scratch.write("mod/common/ideas/a.txt", "ideas = { country = { a = { } } }\n");
    let ws = workspace("cache", json!([{ "kind": "mod", "path": scratch.dir("mod"), "loadOrder": 1, "replacePaths": [] }]));
    let options = patterns(&["common/ideas/**/*.txt"]);
    let first = scan(&ws, &options).unwrap();
    let second = scan(&ws, &options).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(first.index.active("idea", "a").is_some());
    let before = generation("cache");
    invalidate("cache");
    assert_eq!(generation("cache"), before + 1);
    let third = scan(&ws, &options).unwrap();
    assert!(!Arc::ptr_eq(&first, &third));
    assert_eq!(first.files.revision, third.files.revision);
    scratch.write("mod/common/ideas/a.txt", "ideas = { country = { b = { } } }\n");
    let fourth = scan(&ws, &options).unwrap();
    assert_ne!(fourth.files.revision, third.files.revision);
    assert!(fourth.index.active("idea", "b").is_some());
    let files = scan_files(&ws, &options).unwrap();
    assert_eq!(files.revision, fourth.files.revision);
}

#[test]
fn installed_game_files_keep_their_bytes_between_scans() {
    let scratch = Scratch::new();
    scratch.write("game/common/ideas/a.txt", "ideas = { country = { a = { } } }\n");
    let ws = workspace("installed", json!([{ "kind": "game", "path": scratch.dir("game"), "loadOrder": 0, "replacePaths": [] }]));
    let options = patterns(&["common/ideas/*.txt"]);
    let first = scan_files(&ws, &options).unwrap();
    invalidate("installed");
    let second = scan_files(&ws, &options).unwrap();
    assert!(Arc::ptr_eq(&first.files[0], &second.files[0]));
    std::thread::sleep(std::time::Duration::from_millis(20));
    scratch.write("game/common/ideas/a.txt", "ideas = { country = { changed = { } } }\n");
    let third = scan_files(&ws, &options).unwrap();
    assert_eq!(third.files[0].bytes, b"ideas = { country = { changed = { } } }\n");
}

#[test]
fn an_overlay_is_indexed_as_given_and_not_cached() {
    let ws = workspace("overlay", json!([]));
    let file = Arc::new(ScannedFile {
        absolute_path: "/m/common/ideas/a.txt".into(),
        display_path: "mod:common/ideas/a.txt".into(),
        relative_path: "common/ideas/a.txt".into(),
        root_kind: RootKind::Mod,
        load_order: 1,
        size: 0,
        modified_ms: 0,
        sha256: String::new(),
        bytes: b"ideas = { country = { proposed = { } } }\n".to_vec(),
        shadowed_by: None,
    });
    let snapshot = scan_from_files(&ws, vec![file.clone()], &ScanOptions::default()).unwrap();
    assert!(snapshot.index.active("idea", "proposed").is_some());
    assert!(Arc::ptr_eq(&snapshot.files.files[0], &file));
    assert!(Arc::ptr_eq(snapshot.index.file_arc("mod:common/ideas/a.txt").unwrap(), &file));
}

#[test]
fn default_patterns_follow_the_configured_roots() {
    let mut ws = workspace("patterns", json!([]));
    let defaults = default_patterns(&ws);
    assert!(defaults.contains(&"common/national_focus/**/*.txt".to_string()));
    assert!(defaults.contains(&"localisation/english/**/*.{yml,yaml}".to_string()));
    assert!(defaults.contains(&"localisation_synced/*.{yml,yaml}".to_string()));
    assert!(defaults.windows(2).all(|w| compare_code_units(&w[0], &w[1]).is_lt()));
    ws.extra.insert("registration".into(), json!({ "roots": { "focus": ["focus_trees\\"] } }));
    assert!(default_patterns(&ws).contains(&"focus_trees/**/*.txt".to_string()));
}

#[test]
fn documented_effect_names_are_the_level_two_headings() {
    let names = documented_command_names("# Effects\r\n## add_ideas\r\n## bad Name\n## set_var  \n##not\n## 9x\n");
    assert_eq!(names.into_iter().collect::<Vec<_>>(), ["add_ideas", "set_var"]);
}

#[test]
fn revisions_hash_the_typescript_fields() {
    let file = Arc::new(ScannedFile {
        absolute_path: "/m/a.txt".into(),
        display_path: "mod:a.txt".into(),
        relative_path: "a.txt".into(),
        root_kind: RootKind::Mod,
        load_order: 1,
        size: 1,
        modified_ms: 5,
        sha256: "ab".into(),
        bytes: Vec::new(),
        shadowed_by: None,
    });
    // canonicalJson of the same array in Node, with keys in sorted order and null for shadowedBy.
    let expected = hash_canonical(&json!([{
        "absolutePath": "/m/a.txt", "displayPath": "mod:a.txt", "loadOrder": 1, "relativePath": "a.txt",
        "rootKind": "mod", "sha256": "ab", "shadowedBy": null
    }]));
    assert_eq!(revision(&[file]), expected);
}

/// The snapshot of one workspace as JSON, for `scripts/snapshot-parity.ts`, which runs this test
/// binary with `HOI4_SNAPSHOT_DUMP` naming a request file: `{ "workspace", "options", "out" }`.
/// The answer holds a cold scan, a warm one after [`invalidate`] (the installed game's bytes kept)
/// and the time of each, in milliseconds.
#[test]
#[ignore = "run by scripts/snapshot-parity.ts with its own inputs"]
fn parity_dump() {
    let Ok(request_path) = std::env::var("HOI4_SNAPSHOT_DUMP") else { return };
    let request: serde_json::Value = serde_json::from_slice(&fs::read(request_path).unwrap()).unwrap();
    let workspace: ToolWorkspace = serde_json::from_value(request["workspace"].clone()).unwrap();
    let options: ScanOptions = serde_json::from_value(request["options"].clone()).unwrap();
    let out = request["out"].as_str().unwrap().to_string();
    let started = std::time::Instant::now();
    let first = scan(&workspace, &options);
    let cold_ms = started.elapsed().as_secs_f64() * 1000.0;
    invalidate(&workspace.id);
    let started = std::time::Instant::now();
    let warm = scan(&workspace, &options);
    let warm_ms = started.elapsed().as_secs_f64() * 1000.0;
    let started = std::time::Instant::now();
    let files_only = scan_files(&workspace, &options);
    let files_ms = started.elapsed().as_secs_f64() * 1000.0;
    let answer = match (first, warm, files_only) {
        (Ok(snapshot), Ok(warm), Ok(files_only)) => {
            let files: Vec<serde_json::Value> = snapshot.files.files.iter().map(|f| serde_json::to_value(f.as_ref()).unwrap()).collect();
            json!({
                "ok": true,
                "revision": snapshot.files.revision,
                "warmRevision": warm.files.revision,
                "filesOnlyRevision": files_only.revision,
                "files": files,
                "symbols": snapshot.index.symbols,
                "references": snapshot.index.references,
                "diagnostics": snapshot.diagnostics,
                "skippedSources": snapshot.index.skipped_sources,
                "skippedSourceCount": snapshot.index.skipped_source_count,
                "complete": snapshot.index.complete,
                "documentedEffects": snapshot.documented_effects,
                "documentedEffectsSha256": snapshot.documented_effects_sha256,
                "timings": { "coldMs": cold_ms, "warmMs": warm_ms, "filesOnlyMs": files_ms },
            })
        }
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => json!({ "ok": false, "code": error.code, "message": error.message }),
    };
    let file = std::io::BufWriter::new(fs::File::create(out).unwrap());
    serde_json::to_writer(file, &answer).unwrap();
}
