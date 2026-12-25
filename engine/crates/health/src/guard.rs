//! `hoi4.script_guard`: every effect, trigger and modifier in the files an agent wrote, checked
//! against the installed game's documentation and the scripted helpers and modifiers the loaded
//! files define.
//!
//! Ported from `src/hoi4_agent_tools/reference/script-guard.ts` and the `scriptGuard` handler of
//! `reference/operations.ts` in packet at5-health. The engine's whole-mod check makes the
//! judgement (called in process); this picks the agent's files and reports what nothing
//! documents or defines.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Value, json};

use crate::check::EngineCheck;
use crate::docs::glob_files;
use crate::jsre;
use crate::paths::{below, is_absolute, mtime_ms, resolve, slashes};
use crate::rules::is_rule_code;
use crate::util::{service_result, slice_units};
use crate::view::{ToolError, ToolResult, View};

/// Script and modifier files an agent writes; other files hold no effects or triggers.
const SCRIPT_PATTERNS: [&str; 3] = ["events/**/*.txt", "common/**/*.txt", "history/**/*.txt"];
const MAX_FILES: usize = 200;
const MAX_PROBLEMS: usize = 40;
const MAX_INVENTED: usize = 40;

fn invented_kind(code: &str) -> Option<&'static str> {
    match code {
        "REF_UNKNOWN_EFFECT" => Some("effect"),
        "REF_UNKNOWN_TRIGGER" => Some("trigger"),
        "LINT_UNKNOWN_MODIFIER" => Some("modifier"),
        _ => None,
    }
}

/// `normalized`: forward slashes, no `mod:` label, no leading `./`.
pub fn normalized(relative_path: &str) -> String {
    let slashed = slashes(relative_path);
    let unlabelled = slashed.strip_prefix("mod:").unwrap_or(&slashed);
    unlabelled.strip_prefix("./").unwrap_or(unlabelled).to_string()
}

/// The families script validation reads, for the guard's second pass.
pub fn is_script_file(file: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^(?:events|common/(?:decisions|national_focus|on_actions|scripted_effects|scripted_triggers))/", false)).is_match(file)
}

/// The files to guard: the named ones, or the mod's script files changed in the last
/// `since_minutes`. File times decide, not Git.
pub fn guarded_files(mod_root: &str, paths: Option<&[String]>, since_minutes: u64, now_ms: f64) -> ToolResult<(Vec<String>, usize)> {
    if let Some(paths) = paths {
        let mut files: Vec<String> = Vec::new();
        for requested in paths {
            let relative = normalized(requested);
            let absolute = resolve(mod_root, &relative);
            if is_absolute(&relative) || !below(mod_root, &absolute) {
                return Err(ToolError::new(
                    "SCRIPT_GUARD_PATH_OUTSIDE_MOD",
                    format!("Pass paths inside the mod, such as events/my_events.txt, not {requested}"),
                ));
            }
            if !fs::metadata(Path::new(&absolute)).map(|m| m.is_file()).unwrap_or(false) {
                return Err(ToolError::new(
                    "SCRIPT_GUARD_FILE_NOT_FOUND",
                    format!("The mod has no file {relative}. The guard checks only the mod's own files, not those of the game or a dependency"),
                ));
            }
            files.push(relative);
        }
        let total = files.len();
        let mut seen = HashSet::new();
        files.retain(|f| seen.insert(f.clone()));
        return Ok((files, total));
    }
    let since = now_ms - since_minutes as f64 * 60_000.0;
    let all = glob_files(Path::new(mod_root), &SCRIPT_PATTERNS);
    let mut changed: Vec<(String, f64)> = Vec::new();
    for file in all {
        if let Some(modified) = mtime_ms(&Path::new(mod_root).join(&file)) {
            if modified >= since {
                changed.push((file, modified));
            }
        }
    }
    changed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let candidates = changed.len();
    Ok((changed.into_iter().take(MAX_FILES).map(|(file, _)| normalized(&file)).collect(), candidates))
}

/// A name in a guarded file that nothing documents or defines.
#[derive(Debug, Clone)]
pub struct InventedName {
    pub name: String,
    pub kind: &'static str,
    pub path: String,
    pub line: u64,
    pub context: Option<String>,
    pub suggestion: Option<String>,
    pub message: String,
}

/// A broken rule of the script extender or of a measured engine fact.
#[derive(Debug, Clone)]
pub struct Problem {
    pub code: String,
    pub severity: &'static str,
    pub path: String,
    pub line: u64,
    pub message: String,
}

/// The invented names in the guarded files: the engine's findings, plus the names script
/// validation could not resolve. A name both report counts once.
pub fn invented_names(check: &EngineCheck, files: &[String], candidates: usize, unresolved: &[InventedName], checked: Vec<Problem>) -> Value {
    let layer = check.layer.as_deref();
    let wanted: HashSet<String> = files.iter().map(|f| f.to_lowercase()).collect();
    let mut found: Vec<InventedName> = check
        .findings
        .iter()
        .filter(|finding| {
            invented_kind(&finding.code).is_some() && Some(finding.layer.as_str()) == layer && wanted.contains(&normalized(&finding.path).to_lowercase())
        })
        .map(|finding| InventedName {
            name: finding.subject.clone().unwrap_or_default(),
            kind: invented_kind(&finding.code).unwrap_or("effect"),
            path: normalized(&finding.path),
            line: u64::from(finding.line.max(1)),
            context: finding.context.clone(),
            suggestion: finding.suggestion.clone(),
            message: finding.message.clone(),
        })
        .collect();
    let mut seen: HashSet<String> = found.iter().map(|n| format!("{}\0{}\0{}", n.path, n.line, n.name)).collect();
    for name in unresolved {
        let key = format!("{}\0{}\0{}", normalized(&name.path), name.line, name.name);
        if seen.contains(&key) || !wanted.contains(&normalized(&name.path).to_lowercase()) {
            continue;
        }
        seen.insert(key);
        let mut copy = name.clone();
        copy.path = normalized(&name.path);
        found.push(copy);
    }
    found.sort_by(|a, b| a.path.encode_utf16().cmp(b.path.encode_utf16()).then(a.line.cmp(&b.line)));
    let mut counts = (0u64, 0u64, 0u64);
    let mut per_file: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    for name in &found {
        match name.kind {
            "effect" => counts.0 += 1,
            "trigger" => counts.1 += 1,
            _ => counts.2 += 1,
        }
        *per_file.entry(name.path.as_str()).or_default() += 1;
    }
    let listed: Vec<Value> = found
        .iter()
        .take(MAX_INVENTED)
        .map(|name| {
            let mut entry = json!({
                "name": slice_units(&name.name, 256),
                "kind": name.kind,
                "path": slice_units(&name.path, 1024),
                "line": name.line,
                "message": slice_units(&name.message, 300),
            });
            if let Some(context) = &name.context {
                entry["context"] = json!(slice_units(context, 256));
            }
            if let Some(suggestion) = &name.suggestion {
                entry["suggestion"] = json!(slice_units(suggestion, 256));
            }
            entry
        })
        .collect();
    // Rules the engine judges in the guarded files, such as a use of the script extender.
    let mut problems: Vec<Problem> = checked.into_iter().map(|p| Problem { path: normalized(&p.path), ..p }).collect();
    problems.extend(
        check
            .findings
            .iter()
            .filter(|f| {
                is_rule_code(&f.code) && f.severity != "info" && Some(f.layer.as_str()) == layer && wanted.contains(&normalized(&f.path).to_lowercase())
            })
            .map(|f| Problem {
                code: f.code.clone(),
                severity: if f.severity == "error" { "error" } else { "warning" },
                path: normalized(&f.path),
                line: u64::from(f.line.max(1)),
                message: f.message.clone(),
            }),
    );
    problems.sort_by(|a, b| a.path.encode_utf16().cmp(b.path.encode_utf16()).then(a.line.cmp(&b.line)));
    let listed_problems: Vec<Value> = problems
        .iter()
        .take(MAX_PROBLEMS)
        .map(|p| json!({ "code": p.code, "severity": p.severity, "path": slice_units(&p.path, 1024), "line": p.line, "message": slice_units(&p.message, 400) }))
        .collect();
    let verdict = if !found.is_empty() {
        "invented"
    } else if !problems.is_empty() {
        "problems"
    } else {
        "clean"
    };
    json!({
        "verdict": verdict,
        "filesChecked": files.len(),
        "filesOmitted": candidates.saturating_sub(files.len()),
        "counts": { "effect": counts.0, "trigger": counts.1, "modifier": counts.2 },
        "files": files.iter().take(50).map(|file| json!({ "path": file, "invented": per_file.get(file.as_str()).copied().unwrap_or(0) })).collect::<Vec<_>>(),
        "invented": listed,
        "inventedOmitted": found.len().saturating_sub(MAX_INVENTED),
        "problems": listed_problems,
        "problemsOmitted": problems.len().saturating_sub(MAX_PROBLEMS),
    })
}

/// Milliseconds since the epoch, as `Date.now()`.
pub fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// The `ServiceResult` of the guard from its data.
pub fn guard_result(view: &View, data: Value) -> Value {
    let clean = data["verdict"] == "clean";
    let invented =
        data["counts"]["effect"].as_u64().unwrap_or(0) + data["counts"]["trigger"].as_u64().unwrap_or(0) + data["counts"]["modifier"].as_u64().unwrap_or(0);
    let files_checked = data["filesChecked"].as_u64().unwrap_or(0);
    let broken = data["problems"].as_array().map_or(0, Vec::len) as u64 + data["problemsOmitted"].as_u64().unwrap_or(0);
    let found_invented = data["verdict"] == "invented";
    let mut result = service_result(&view.id, data);
    result["code"] = json!("SCRIPT_GUARD_CHECKED");
    result["validation"] = json!({
        "passed": clean,
        "checks": [{
            "id": "script-guard",
            "passed": clean,
            "message": if clean {
                format!("Every effect, trigger and modifier in {files_checked} files is documented or defined")
            } else if found_invented {
                format!("{invented} names in {files_checked} files are neither documented nor defined")
            } else {
                format!("{broken} rules of the script extender or the engine are broken in {files_checked} files")
            },
        }],
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::{EngineCheck, EngineFinding};

    fn finding(code: &str, path: &str, line: u32, subject: &str) -> EngineFinding {
        EngineFinding {
            code: code.into(),
            severity: "error".into(),
            message: format!("{subject} is unknown"),
            path: path.into(),
            layer: "mod".into(),
            line,
            column: 1,
            subject: Some(subject.into()),
            context: None,
            suggestion: None,
        }
    }

    #[test]
    fn invented_names_count_once_and_sort_by_path_and_line() {
        let check = EngineCheck {
            layer: Some("mod".into()),
            findings: vec![
                finding("REF_UNKNOWN_EFFECT", "events/b.txt", 9, "foo"),
                finding("REF_UNKNOWN_TRIGGER", "events/a.txt", 3, "bar"),
                finding("OTHER", "events/a.txt", 1, "x"),
            ],
        };
        let files = vec!["events/a.txt".to_string(), "events/b.txt".to_string()];
        let unresolved =
            [InventedName { name: "foo".into(), kind: "effect", path: "events/b.txt".into(), line: 9, context: None, suggestion: None, message: "m".into() }];
        let out = invented_names(&check, &files, 2, &unresolved, Vec::new());
        assert_eq!(out["verdict"], "invented");
        assert_eq!(out["counts"]["effect"], 1);
        assert_eq!(out["invented"][0]["path"], "events/a.txt");
        assert_eq!(out["invented"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_broken_rule_of_a_guarded_file_is_not_clean() {
        let check = EngineCheck {
            layer: Some("mod".into()),
            findings: vec![finding("HSE_STUB_MISSING", "events/a.txt", 3, "hse_present"), finding("LINT_CONSTANT_BASE_RANDOM", "events/b.txt", 4, "x")],
        };
        let files = vec!["events/a.txt".to_string()];
        let out = invented_names(&check, &files, 1, &[], Vec::new());
        assert_eq!(out["verdict"], "problems");
        assert_eq!(out["problems"].as_array().map(Vec::len), Some(1));
        assert_eq!(out["problems"][0]["line"], 3);
        let clean = invented_names(&EngineCheck::default(), &files, 3, &[], Vec::new());
        assert_eq!((clean["verdict"].as_str(), clean["filesOmitted"].as_u64()), (Some("clean"), Some(2)));
    }

    #[test]
    fn guards_the_files_changed_in_the_window_and_the_named_ones() {
        let root = std::env::temp_dir().join(format!("hoi4-guard-{}", std::process::id()));
        for (file, age) in [("events/new.txt", 0), ("common/ideas/old.txt", 3 * 3600)] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().expect("has a folder")).expect("folder");
            fs::write(&path, "x = 1\n").expect("file");
            let time = SystemTime::now() - std::time::Duration::from_secs(age);
            fs::File::options().write(true).open(&path).expect("open").set_modified(time).expect("age");
        }
        let mod_root = root.to_string_lossy().into_owned();
        let changed = guarded_files(&mod_root, None, 120, now_ms()).expect("guarded");
        assert_eq!(changed.0, ["events/new.txt"]);
        assert_eq!(guarded_files(&mod_root, None, 600, now_ms()).expect("guarded").0, ["events/new.txt", "common/ideas/old.txt"]);
        let named = guarded_files(&mod_root, Some(&["mod:common/ideas/old.txt".to_string()]), 120, now_ms()).expect("named");
        assert_eq!(named.0, ["common/ideas/old.txt"]);
        let missing = guarded_files(&mod_root, Some(&["events/missing.txt".to_string()]), 120, now_ms()).unwrap_err();
        assert_eq!(missing.code, "SCRIPT_GUARD_FILE_NOT_FOUND");
        assert!(missing.message.contains("only the mod's own files"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn paths_outside_the_mod_are_refused() {
        let error = guarded_files("/mod", Some(&["../x.txt".to_string()]), 120, 0.0).unwrap_err();
        assert_eq!(error.code, "SCRIPT_GUARD_PATH_OUTSIDE_MOD");
    }
}
