//! `hoi4.mod_health`: one call that runs the existing audits and returns the problems that matter
//! most.
//!
//! Ported from `src/hoi4_agent_tools/reference/mod-health.ts` (`rankProblems`) and the
//! `modHealth`, `healthErrorLog`, `healthScript`, `healthEngineCheck`, `healthLocalisation` and
//! `healthAssets` methods of `reference/operations.ts` in packet at5-health. Each audit runs in
//! process: the engine check, the localisation and asset audits through the engine library, the
//! error log and the script check through this crate.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::check;
use crate::descriptions::DESCRIPTIONS;
use crate::docs::glob_files;
use crate::errorlog::{ErrorLogArgs, category_hint, error_log_pattern, mod_changed_after, read_error_log};
use crate::explain::catalogue_match;
use crate::paths::{mtime_ms, parse_iso};
use crate::util::{service_result, slice_units};
use crate::validate::{ValidateRequest, Validator};
use crate::view::{Config, ToolError, ToolResult, View};

const HEALTH_SCRIPT_PATTERNS: [&str; 6] = [
    "events/**/*.txt",
    "common/decisions/**/*.txt",
    "common/national_focus/**/*.txt",
    "common/on_actions/**/*.txt",
    "common/scripted_effects/**/*.txt",
    "common/scripted_triggers/**/*.txt",
];
const HEALTH_SCRIPT_BUDGET: Duration = Duration::from_secs(30);
const HEALTH_SCRIPT_MAX_FILES: usize = 400;
/// Asset findings players would not notice.
const ASSET_INFORMATION: [&str; 4] = ["ASSET_FRAMES_MISMATCH", "ASSET_TEXTURE_NONE", "ASSET_TEXTURE_EMPTY", "ASSET_FLAG_SIZE_CLOSE"];

#[derive(Debug, Clone)]
pub struct HealthFinding {
    pub code: String,
    /// `error` or `warning`.
    pub severity: &'static str,
    pub message: String,
    pub path: Option<String>,
    pub line: Option<i64>,
}

/// A title and fix for a group the check knows best, such as an error.log pattern.
pub struct Description {
    pub title: String,
    pub fix: String,
    pub weight: i64,
    pub next: Option<Value>,
}

pub type Describe = Box<dyn Fn(&str, &[&HealthFinding]) -> Option<Description> + Send>;

pub struct CheckRun {
    pub check: &'static str,
    /// `ran`, `partial`, `unavailable` or `skipped`.
    pub status: &'static str,
    pub ms: f64,
    pub note: Option<String>,
    pub findings: Vec<HealthFinding>,
    /// Findings per code when the check returns only examples of each.
    pub counts: BTreeMap<String, u64>,
    pub describe: Option<Describe>,
}

impl CheckRun {
    fn skipped(check: &'static str) -> CheckRun {
        CheckRun { check, status: "skipped", ms: 0.0, note: None, findings: Vec::new(), counts: BTreeMap::new(), describe: None }
    }
}

fn check_order(check: &str) -> usize {
    ["error_log", "engine_check", "script", "localisation", "assets"].iter().position(|c| *c == check).unwrap_or(5)
}

fn known(code: &str) -> Option<&'static (&'static str, &'static str, &'static str, u32)> {
    DESCRIPTIONS.iter().find(|(c, ..)| *c == code)
}

struct Group {
    run: usize,
    code: String,
    findings: Vec<HealthFinding>,
    count: u64,
}

/// Codes two audits use for the same problem, mapped to one.
fn same_problem(code: &str) -> &str {
    match code {
        "SCRIPT_HSE_STUB_MISSING" => "HSE_STUB_MISSING",
        "SCRIPT_HSE_UNKNOWN_NAME" => "HSE_UNKNOWN_NAME",
        "LOC_KEY_UNDEFINED" => "REF_MISSING_LOCALISATION_KEY",
        other => other,
    }
}

/// Rank the problems of every check that ran; the top `limit` come back with examples.
pub fn rank_problems(runs: &[CheckRun], limit: usize) -> Value {
    // Two audits that report the same kind of problem make one problem, counted once.
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Group> = HashMap::new();
    let mut per_check: HashMap<String, u64> = HashMap::new();
    for (index, run) in runs.iter().enumerate() {
        for finding in &run.findings {
            let code = same_problem(&finding.code).to_string();
            if !groups.contains_key(&code) {
                order.push(code.clone());
                groups.insert(code.clone(), Group { run: index, code: code.clone(), findings: Vec::new(), count: 0 });
            }
            let group = groups.get_mut(&code).expect("inserted above");
            if group.run == index {
                group.findings.push(finding.clone());
            }
            let counter = per_check.entry(format!("{}\0{code}", run.check)).or_default();
            *counter += 1;
            group.count = group.count.max(*counter).max(run.counts.get(&finding.code).copied().unwrap_or(0));
        }
    }
    struct Problem {
        check: &'static str,
        severity: &'static str,
        code: String,
        title: String,
        count: u64,
        examples: Vec<Value>,
        fix: String,
        next: Option<Value>,
        weight: i64,
    }
    let mut problems: Vec<Problem> = Vec::new();
    for code in &order {
        let group = &groups[code];
        let run = &runs[group.run];
        let severity = if group.findings.iter().any(|f| f.severity == "error") { "error" } else { "warning" };
        let refs: Vec<&HealthFinding> = group.findings.iter().collect();
        let own = run.describe.as_ref().and_then(|describe| describe(&group.code, &refs));
        let known = known(&group.code);
        let weight = own.as_ref().map(|o| o.weight).or(known.map(|k| i64::from(k.3))).unwrap_or(if severity == "error" { 60 } else { 30 });
        let next = own.as_ref().and_then(|o| o.next.clone());
        let title = own.as_ref().map(|o| o.title.clone()).or(known.map(|k| k.1.to_string())).unwrap_or_else(|| group.findings[0].message.clone());
        let fix = own
            .as_ref()
            .map(|o| o.fix.clone())
            .or(known.map(|k| k.2.to_string()))
            .unwrap_or_else(|| "Read the examples and fix each place they name.".to_string());
        problems.push(Problem {
            check: run.check,
            severity,
            code: group.code.clone(),
            title: slice_units(&title, 300),
            count: group.count,
            examples: group
                .findings
                .iter()
                .take(2)
                .map(|f| {
                    let mut example = json!({ "message": slice_units(&f.message, 300) });
                    if let Some(path) = &f.path {
                        example["path"] = json!(slice_units(path, 1024));
                    }
                    if let Some(line) = f.line.filter(|l| *l >= 1) {
                        example["line"] = json!(line);
                    }
                    example
                })
                .collect(),
            fix: slice_units(&fix, 400),
            next,
            weight,
        });
    }
    problems.sort_by(|a, b| {
        (b.severity == "error")
            .cmp(&(a.severity == "error"))
            .then(b.weight.cmp(&a.weight))
            .then(b.count.cmp(&a.count))
            .then(check_order(a.check).cmp(&check_order(b.check)))
            .then_with(|| a.code.encode_utf16().cmp(b.code.encode_utf16()))
    });
    let total = problems.len();
    let findings_total: u64 = problems.iter().map(|p| p.count).sum();
    let errors = problems.iter().filter(|p| p.severity == "error").count();
    let top: Vec<Value> = problems
        .iter()
        .take(limit)
        .enumerate()
        .map(|(index, p)| {
            let mut problem = json!({
                "rank": index + 1,
                "check": p.check,
                "severity": p.severity,
                "code": p.code,
                "title": p.title,
                "count": p.count,
                "examples": p.examples,
                "fix": p.fix,
            });
            if let Some(next) = &p.next {
                problem["next"] = next.clone();
            }
            problem
        })
        .collect();
    let ran = runs.iter().filter(|r| r.status == "ran" || r.status == "partial").count();
    let complete = runs.iter().all(|r| r.status == "ran" || r.status == "skipped");
    json!({
        "verdict": if total > 0 { "problems" } else if complete { "healthy" } else { "incomplete" },
        "problems": top,
        "totals": {
            "problems": total,
            "findings": findings_total,
            "errors": errors,
            "warnings": total - errors,
            "omitted": total.saturating_sub(top.len()),
        },
        "checks": runs.iter().map(|run| {
            let counted: u64 = run.counts.values().sum();
            let mut entry = json!({
                "check": run.check,
                "status": run.status,
                "ms": run.ms.round(),
                "findings": (run.findings.len() as u64).max(counted),
            });
            if let Some(note) = &run.note {
                entry["note"] = json!(slice_units(note, 300));
            }
            entry
        }).collect::<Vec<_>>(),
        "checksRun": ran,
    })
}

fn timed(check: &'static str, wanted: &HashSet<&str>, run: impl FnOnce() -> ToolResult<CheckRun>) -> CheckRun {
    if !wanted.contains(check) {
        return CheckRun::skipped(check);
    }
    let started = Instant::now();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    match outcome {
        Ok(Ok(mut done)) => {
            done.check = check;
            done.ms = ms;
            done
        }
        Ok(Err(error)) => CheckRun {
            check,
            status: "unavailable",
            ms,
            note: Some(format!("{}: {}", error.code, error.message)),
            findings: Vec::new(),
            counts: BTreeMap::new(),
            describe: None,
        },
        Err(_) => CheckRun {
            check,
            status: "unavailable",
            ms,
            note: Some("INTERNAL_ERROR: the check failed unexpectedly".to_string()),
            findings: Vec::new(),
            counts: BTreeMap::new(),
            describe: None,
        },
    }
}

fn ran(findings: Vec<HealthFinding>) -> CheckRun {
    CheckRun { check: "", status: "ran", ms: 0.0, note: None, findings, counts: BTreeMap::new(), describe: None }
}

/// The mod's own entries of the last launch's error.log, grouped by what they report.
fn health_error_log(view: &View, config: &Config) -> ToolResult<CheckRun> {
    let input = ErrorLogArgs { scope: "mod".into(), category: None, query: None, limit: 50, offset: 0 };
    let log = read_error_log(view, &input, config.game_user_root.as_deref())?;
    if log["launch"]["modLoaded"] == json!(false) {
        return Ok(CheckRun {
            check: "",
            status: "partial",
            ms: 0.0,
            note: Some("The last game launch did not load this mod, so its error.log says nothing about it".to_string()),
            findings: Vec::new(),
            counts: BTreeMap::new(),
            describe: None,
        });
    }
    let stale = mod_changed_after(&view.mod_root, log["log"]["modifiedAt"].as_str().and_then(parse_iso).unwrap_or(0.0));
    let entries: Vec<&Value> = log["entries"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let findings: Vec<HealthFinding> = entries
        .iter()
        .filter(|entry| entry["source"]["layer"] == "mod")
        .map(|entry| {
            let message = entry["message"].as_str().unwrap_or("").to_string();
            let id = catalogue_match(&message).map(|m| m.id.clone()).unwrap_or_else(|| entry["category"].as_str().unwrap_or("other").to_string());
            HealthFinding {
                code: format!("LOG_{}", id.to_uppercase()),
                severity: "error",
                message,
                path: entry["source"]["relativePath"].as_str().map(str::to_string),
                line: entry["source"]["line"].as_i64(),
            }
        })
        .collect();
    let categories: HashMap<String, String> =
        entries.iter().map(|e| (e["message"].as_str().unwrap_or("").to_string(), e["category"].as_str().unwrap_or("other").to_string())).collect();
    // `Array.find` takes the first entry of a message.
    let mut first_category: HashMap<String, String> = HashMap::new();
    for entry in &entries {
        first_category.entry(entry["message"].as_str().unwrap_or("").to_string()).or_insert_with(|| entry["category"].as_str().unwrap_or("other").to_string());
    }
    let _ = categories;
    let is_stale = stale.is_some();
    let describe: Describe = Box::new(move |_code, examples| {
        let first = examples.first()?.message.clone();
        let category = first_category.get(&first).cloned().unwrap_or_else(|| "other".to_string());
        Some(Description {
            title: format!("The game reports: {}", error_log_pattern(&first)),
            fix: format!("{} hoi4.explain_error explains each line.", category_hint(&category)),
            weight: (if category == "syntax" { 100 } else { 90 }) - if is_stale { 30 } else { 0 },
            next: Some(json!({ "tool": "hoi4.explain_error", "arguments": { "line": slice_units(&first, 1000) } })),
        })
    });
    Ok(CheckRun {
        check: "",
        status: if stale.is_none() { "ran" } else { "partial" },
        ms: 0.0,
        note: stale.map(|s| format!("{} mod files changed after the log was written; relaunch the game for a current log", s.files)),
        findings,
        counts: BTreeMap::new(),
        describe: Some(describe),
    })
}

/// The engine's whole-mod check: findings in the mod's own layer.
fn health_engine_check(view: &View) -> ToolResult<CheckRun> {
    let report = check::run(view);
    let layer = report.layer.clone();
    let findings = report
        .findings
        .into_iter()
        .filter(|f| Some(&f.layer) == layer.as_ref() && f.severity != "info")
        .map(|f| HealthFinding {
            code: f.code,
            severity: if f.severity == "error" { "error" } else { "warning" },
            message: f.message,
            path: Some(f.path),
            line: Some(i64::from(f.line)),
        })
        .collect();
    Ok(ran(findings))
}

fn engine_request(view: &View, extra: Value) -> Value {
    let mut request = json!({ "dependencies": view.dependency_roots, "includeDlc": view.dlc_layers > 0 });
    if let Some(game) = &view.game_root {
        request["game"] = json!(game);
    }
    if view.registration_kind != "game" {
        request["mod"] = json!(view.mod_root);
    }
    if let (Some(target), Some(extra)) = (request.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    request
}

fn engine_answer(text: &str, respond: fn(&str) -> (String, u8)) -> ToolResult<Value> {
    let (answer, _) = respond(text);
    let value: Value = serde_json::from_str(&answer).map_err(|e| ToolError::new("ENGINE_UNAVAILABLE", format!("the engine answered out of shape: {e}")))?;
    if let Some(error) = value.get("error") {
        return Err(ToolError::new(
            error["code"].as_str().unwrap_or("ENGINE_UNAVAILABLE"),
            error["message"].as_str().unwrap_or("the engine refused the request"),
        ));
    }
    Ok(value)
}

/// The engine's localisation audit; information is not a problem players see.
fn health_localisation(view: &View) -> ToolResult<CheckRun> {
    let request = engine_request(view, json!({ "mode": "audit", "limit": 2 }));
    let answer = engine_answer(&request.to_string(), hoi4_engine::localisation::respond_json)?;
    let problems: Vec<&Value> = answer["audit"]["problems"].as_array().map(|a| a.iter().filter(|p| p["severity"] == "warning").collect()).unwrap_or_default();
    let codes: HashSet<&str> = problems.iter().filter_map(|p| p["code"].as_str()).collect();
    let findings = problems
        .iter()
        .map(|p| HealthFinding {
            code: p["code"].as_str().unwrap_or("").to_string(),
            severity: "warning",
            message: p["message"].as_str().unwrap_or("").to_string(),
            path: p["path"].as_str().map(str::to_string),
            line: p["line"].as_i64(),
        })
        .collect();
    let counts = answer["audit"]["counts"]
        .as_object()
        .map(|m| m.iter().filter(|(code, _)| codes.contains(code.as_str())).map(|(code, n)| (code.clone(), n.as_u64().unwrap_or(0))).collect())
        .unwrap_or_default();
    Ok(CheckRun { counts, ..ran(findings) })
}

/// A mod `interface/credits.txt` shorter than about 90 lines aborted the game at the main menu
/// with `std::bad_alloc` and left nothing in error.log (issue 191, Linux, game 1.19.4.2). The
/// limit is that observed length, not the length of the game's own file.
const CREDITS_PATH: &str = "interface/credits.txt";
const CREDITS_MINIMUM_LINES: usize = 90;

fn credits_finding(mod_root: &str) -> Option<HealthFinding> {
    let bytes = std::fs::read(Path::new(mod_root).join(CREDITS_PATH)).ok()?;
    let breaks = bytes.iter().enumerate().filter(|&(i, &b)| b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))).count();
    let open_line = bytes.last().is_some_and(|&b| b != b'\r' && b != b'\n');
    let lines = breaks + usize::from(open_line);
    (lines < CREDITS_MINIMUM_LINES).then(|| HealthFinding {
        code: "ASSET_CREDITS_TOO_SHORT".to_string(),
        severity: "error",
        message: format!("{CREDITS_PATH} has {lines} lines. A file shorter than about {CREDITS_MINIMUM_LINES} lines crashed the game at the main menu (std::bad_alloc, nothing in error.log)."),
        path: Some(CREDITS_PATH.to_string()),
        line: None,
    })
}

/// The engine's sprite and flag audits, without what players would not notice.
fn health_assets(view: &View) -> ToolResult<CheckRun> {
    let mut findings: Vec<HealthFinding> = Vec::new();
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    if let Some(credits) = credits_finding(&view.mod_root) {
        counts.insert(credits.code.clone(), 1);
        findings.push(credits);
    }
    for kind in ["sprite", "flag"] {
        let request = engine_request(view, json!({ "kind": kind, "audit": true, "limit": 2 }));
        let answer = engine_answer(&request.to_string(), hoi4_engine::assets::respond_json)?;
        for problem in answer["problems"].as_array().into_iter().flatten() {
            let code = problem["code"].as_str().unwrap_or("");
            if problem["severity"] != "warning" || ASSET_INFORMATION.contains(&code) {
                continue;
            }
            findings.push(HealthFinding {
                code: code.to_string(),
                severity: "warning",
                message: problem["message"].as_str().unwrap_or("").to_string(),
                path: problem["path"].as_str().map(str::to_string),
                line: problem["line"].as_i64(),
            });
        }
        for (code, count) in answer["counts"].as_object().into_iter().flatten() {
            if !ASSET_INFORMATION.contains(&code.as_str()) {
                *counts.entry(code.clone()).or_default() += count.as_u64().unwrap_or(0);
            }
        }
    }
    let codes: HashSet<&str> = findings.iter().map(|f| f.code.as_str()).collect();
    let counts = counts.into_iter().filter(|(code, _)| codes.contains(code.as_str())).collect();
    Ok(CheckRun { counts, ..ran(findings) })
}

/// Validate the mod's script files: the ones other audits named, then the newest.
fn health_script(view: &View, config: &Config, named: mpsc::Receiver<HashSet<String>>) -> ToolResult<CheckRun> {
    let files = glob_files(Path::new(&view.mod_root), &HEALTH_SCRIPT_PATTERNS);
    // One scan serves every file.
    let mut validator = Validator::new(view, config);
    if !files.is_empty() {
        validator.prepare()?;
    }
    let named = named.recv().unwrap_or_default();
    let modified: HashMap<&String, f64> = files.iter().map(|f| (f, mtime_ms(&Path::new(&view.mod_root).join(f)).unwrap_or(0.0))).collect();
    let mut ordered: Vec<&String> = files.iter().collect();
    ordered.sort_by(|left, right| {
        named
            .contains(*right)
            .cmp(&named.contains(*left))
            .then(modified[right].partial_cmp(&modified[left]).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| left.encode_utf16().cmp(right.encode_utf16()))
    });
    // The budget counts checking files, not the scan before the first one.
    let deadline = Instant::now() + HEALTH_SCRIPT_BUDGET;
    let mut findings: Vec<HealthFinding> = Vec::new();
    let mut checked = 0usize;
    for file in ordered.iter().take(HEALTH_SCRIPT_MAX_FILES) {
        if Instant::now() > deadline {
            break;
        }
        let validated = validator.validate(&ValidateRequest::file((*file).clone(), 32))?;
        checked += 1;
        for finding in validated["findings"].as_array().into_iter().flatten() {
            let status = finding["status"].as_str().unwrap_or("");
            if status == "error" || status == "warning" {
                findings.push(HealthFinding {
                    code: finding["code"].as_str().unwrap_or("").to_string(),
                    severity: if status == "error" { "error" } else { "warning" },
                    message: finding["message"].as_str().unwrap_or("").to_string(),
                    path: Some((*file).clone()),
                    line: finding["line"].as_i64(),
                });
            }
        }
    }
    let all = checked == files.len();
    let note = (!all).then(|| {
        let reason =
            if Instant::now() > deadline { "within the time budget".to_string() } else { format!("the most one call checks ({HEALTH_SCRIPT_MAX_FILES})") };
        format!(
            "Checked {checked} of {} script files, {reason}: files other audits named first, then the newest. hoi4.script_validate checks any other file",
            files.len()
        )
    });
    Ok(CheckRun { status: if all { "ran" } else { "partial" }, note, ..ran(findings) })
}

/// A pass that covered only part of the mod (an audit partial or unavailable) as a failed
/// validation check of its own, so its findings are never read as the whole mod's.
fn coverage_check(checks: &Value) -> Option<Value> {
    let parts: Vec<String> = checks
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let status = entry["status"].as_str().filter(|s| *s == "partial" || *s == "unavailable")?;
            let note = entry["note"].as_str().map(|n| format!(" ({n})")).unwrap_or_default();
            Some(format!("{} {status}{note}", entry["check"].as_str().unwrap_or("")))
        })
        .collect();
    (!parts.is_empty())
        .then(|| json!({ "id": "mod-health-coverage", "passed": false, "message": slice_units(&format!("Not the whole mod: {}", parts.join("; ")), 1000) }))
}

/// The whole `hoi4.mod_health` answer.
pub fn mod_health_tool(view: &View, config: &Config, arguments: &Value) -> ToolResult<Value> {
    let wanted: Vec<String> = match arguments.get("checks").and_then(Value::as_array) {
        Some(list) => list.iter().filter_map(|c| c.as_str().map(str::to_string)).collect(),
        None => ["error_log", "engine_check", "script", "localisation", "assets"].iter().map(|s| (*s).to_string()).collect(),
    };
    let wanted: HashSet<&str> = wanted.iter().map(String::as_str).collect();
    let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
    // Each engine audit loads the game and the mod on its own and uses every core, so they run one
    // after the other, the quick ones first. The whole-mod check runs beside that chain, and the
    // script check beside both.
    let (sender, receiver) = mpsc::channel::<HashSet<String>>();
    let (error_log, localisation, assets, engine_check, script) = std::thread::scope(|scope| {
        let early = scope.spawn(|| {
            let error_log = timed("error_log", &wanted, || health_error_log(view, config));
            let localisation = timed("localisation", &wanted, || health_localisation(view));
            let assets = timed("assets", &wanted, || health_assets(view));
            let named: HashSet<String> =
                [&error_log, &localisation, &assets].iter().flat_map(|run| run.findings.iter().filter_map(|f| f.path.clone())).collect();
            let _ = sender.send(named);
            (error_log, localisation, assets)
        });
        let engine = scope.spawn(|| timed("engine_check", &wanted, || health_engine_check(view)));
        let script = scope.spawn(move || {
            let started_wanted = wanted.contains("script");
            if started_wanted { timed("script", &wanted, || health_script(view, config, receiver)) } else { CheckRun::skipped("script") }
        });
        let (error_log, localisation, assets) =
            early.join().unwrap_or_else(|_| (CheckRun::skipped("error_log"), CheckRun::skipped("localisation"), CheckRun::skipped("assets")));
        (
            error_log,
            localisation,
            assets,
            engine.join().unwrap_or_else(|_| CheckRun::skipped("engine_check")),
            script.join().unwrap_or_else(|_| CheckRun::skipped("script")),
        )
    });
    let data = rank_problems(&[error_log, engine_check, script, localisation, assets], limit);
    let verdict = data["verdict"].as_str().unwrap_or("").to_string();
    let mut result = service_result(&view.id, data.clone());
    result["code"] = json!("MOD_HEALTH_CHECKED");
    result["validation"] = json!({
        "passed": verdict == "healthy",
        "checks": [{
            "id": "mod-health",
            "passed": verdict == "healthy",
            "message": match verdict.as_str() {
                "healthy" => "Every audit ran and found no problem".to_string(),
                "incomplete" => "No problem found, but an audit could not run".to_string(),
                _ => format!("{} kinds of problem, {} findings", data["totals"]["problems"], data["totals"]["findings"]),
            },
        }],
    });
    if let Some(coverage) = coverage_check(&data["checks"]) {
        result["validation"]["passed"] = json!(false);
        if let Some(checks) = result["validation"]["checks"].as_array_mut() {
            checks.push(coverage);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(code: &str, severity: &'static str, message: &str) -> HealthFinding {
        HealthFinding { code: code.into(), severity, message: message.into(), path: Some("events/a.txt".into()), line: Some(3) }
    }

    fn run(check: &'static str, findings: Vec<HealthFinding>) -> CheckRun {
        CheckRun { check, ..ran(findings) }
    }

    #[test]
    fn a_partial_pass_fails_coverage_and_names_what_it_skipped() {
        let check = coverage_check(&json!([
            { "check": "error_log", "status": "ran" },
            { "check": "script", "status": "partial", "note": "Checked 397 of 1499 script files" },
            { "check": "assets", "status": "skipped" },
        ]))
        .expect("one audit was partial");
        assert_eq!(check["passed"], false);
        assert_eq!(check["message"], "Not the whole mod: script partial (Checked 397 of 1499 script files)");
        assert!(coverage_check(&json!([{ "check": "script", "status": "ran" }])).is_none());
    }

    #[test]
    fn problems_rank_by_severity_then_weight_then_count() {
        let runs = [
            run(
                "engine_check",
                vec![finding("LINT_FLAG_NEVER_SET", "warning", "a"), finding("REF_UNKNOWN_EFFECT", "error", "b"), finding("REF_UNKNOWN_EFFECT", "error", "c")],
            ),
            run("localisation", vec![finding("LOC_KEY_UNDEFINED", "warning", "d")]),
        ];
        let out = rank_problems(&runs, 10);
        assert_eq!(out["verdict"], "problems");
        assert_eq!(out["problems"][0]["code"], "REF_UNKNOWN_EFFECT");
        assert_eq!(out["problems"][0]["count"], 2);
        assert_eq!(out["problems"][1]["code"], "REF_MISSING_LOCALISATION_KEY");
        assert_eq!(out["totals"]["errors"], 1);
    }

    #[test]
    fn one_problem_that_two_audits_report_counts_once() {
        let flags = (0..40).map(|_| finding("LINT_FLAG_NEVER_SET", "warning", "f"));
        let engine: Vec<_> = flags
            .chain([
                finding("REF_UNKNOWN_EFFECT", "error", "a"),
                finding("REF_UNKNOWN_EFFECT", "error", "b"),
                finding("REF_UNKNOWN_EFFECT", "error", "c"),
                finding("REF_MISSING_LOCALISATION_KEY", "error", "d"),
            ])
            .collect();
        let mut localisation = run("localisation", vec![finding("LOC_KEY_UNDEFINED", "warning", "e")]);
        localisation.counts.insert("LOC_KEY_UNDEFINED".to_string(), 4);
        let out = rank_problems(&[run("engine_check", engine), localisation], 10);
        assert_eq!(out["problems"][0]["code"], "REF_UNKNOWN_EFFECT");
        assert_eq!(out["problems"][0]["title"], "Effects the game does not know");
        assert_eq!(out["problems"][0]["examples"].as_array().map(Vec::len), Some(2));
        assert_eq!(out["problems"][1]["code"], "REF_MISSING_LOCALISATION_KEY");
        assert_eq!(out["problems"][1]["count"], 4);
        assert_eq!(out["totals"], json!({ "problems": 3, "findings": 47, "errors": 2, "warnings": 1, "omitted": 0 }));
        assert_eq!(rank_problems(&[run("script", ["A", "B", "C", "D"].iter().map(|c| finding(c, "warning", "m")).collect())], 2)["totals"]["omitted"], 2);
    }

    #[test]
    fn a_check_describes_its_own_groups() {
        let mut log = run("error_log", vec![finding("LOG_INVALID_TRIGGER", "error", "a")]);
        log.describe =
            Some(Box::new(|_, _| Some(Description { title: "The game reports: invalid trigger".into(), fix: "Fix it.".into(), weight: 90, next: None })));
        let out = rank_problems(&[log, run("engine_check", vec![finding("REF_UNKNOWN_EFFECT", "error", "b")])], 10);
        assert_eq!(out["problems"][0]["code"], "LOG_INVALID_TRIGGER");
        assert_eq!(out["problems"][0]["fix"], "Fix it.");
    }

    #[test]
    fn no_findings_is_healthy_only_when_every_check_ran() {
        assert_eq!(rank_problems(&[run("assets", vec![])], 10)["verdict"], "healthy");
        let unavailable = CheckRun { status: "unavailable", ..run("assets", vec![]) };
        assert_eq!(rank_problems(&[unavailable], 10)["verdict"], "incomplete");
    }
}
