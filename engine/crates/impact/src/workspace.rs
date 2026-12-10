//! The scan roots, the glob patterns and the limits of a tool call's workspace.
//!
//! Adapted from `src/hoi4_agent_tools/core/engine.ts` (`defaultPatterns`, `under`,
//! `englishLocalisationPatterns`) and the root filter of `core/scanner.ts` (`WorkspaceScanner.scan`).
//! The server resolved the workspace and checked its roots, so every path here is canonical and
//! inside a configured root.

use std::path::PathBuf;

use hoi4_core::canonical::compare_code_units;
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::{Limits, Root, RootKind};
use serde_json::Value;

use crate::wire::{Outcome, ServiceError};

fn under(roots: &[String], glob: &str) -> Vec<String> {
    roots.iter().map(|root| format!("{}/{glob}", root.replace('\\', "/").trim_end_matches('/'))).collect()
}

fn english_localisation(roots: &[String]) -> Vec<String> {
    let mut patterns = under(roots, "english/**/*.{yml,yaml}");
    patterns.extend(under(roots, "*.{yml,yaml}"));
    patterns
}

/// The folder lists of `registration.roots`, each with the schema's default when absent.
struct SourceRoots {
    localisation: Vec<String>,
    interface: Vec<String>,
    gfx: Vec<String>,
    map: Vec<String>,
    focus: Vec<String>,
    scripted_gui: Vec<String>,
    states: Vec<String>,
}

fn folders(roots: Option<&Value>, key: &str, default: &[&str]) -> Vec<String> {
    match roots.and_then(|roots| roots.get(key)).and_then(Value::as_array) {
        Some(list) => list.iter().filter_map(|value| value.as_str().map(str::to_string)).collect(),
        None => default.iter().map(|value| (*value).to_string()).collect(),
    }
}

fn source_roots(workspace: &ToolWorkspace) -> SourceRoots {
    let roots = workspace.extra.get("registration").and_then(|registration| registration.get("roots"));
    SourceRoots {
        localisation: folders(roots, "localisation", &["localisation", "localisation_synced"]),
        interface: folders(roots, "interface", &["interface"]),
        gfx: folders(roots, "gfx", &["gfx"]),
        map: folders(roots, "map", &["map"]),
        focus: folders(roots, "focus", &["common/national_focus"]),
        scripted_gui: folders(roots, "scriptedGui", &["common/scripted_guis"]),
        states: folders(roots, "states", &["history/states"]),
    }
}

/// `defaultPatterns`: the glob patterns of the shared scan, relative to each root.
pub fn default_patterns(workspace: &ToolWorkspace) -> Vec<String> {
    let roots = source_roots(workspace);
    let mut patterns: Vec<String> = Vec::new();
    patterns.extend(under(&roots.focus, "**/*.txt"));
    patterns.extend(under(&roots.focus, "**/*.focus-plan.json"));
    patterns.push("common/continuous_focus/**/*.txt".into());
    patterns.extend(under(&roots.scripted_gui, "**/*.txt"));
    for folder in [
        "common/decisions",
        "common/ideas",
        "common/characters",
        "common/scripted_effects",
        "common/scripted_triggers",
        "common/script_constants",
        "common/mtth",
        "common/ai_strategy",
        "common/ai_strategy_plans",
        "common/ai_focuses",
        "common/on_actions",
        "common/operations",
        "common/raids",
        "common/bop",
        "common/resistance_compliance_modifiers",
        "common/special_projects",
        "common/technologies",
        "common/technology_tags",
        "common/technology_sharing",
        "common/doctrines",
        "common/units",
        "common/unit_tags",
        "common/buildings",
        "common/abilities",
    ] {
        patterns.push(format!("{folder}/**/*.txt"));
    }
    patterns.push("common/combat_tactics.txt".into());
    patterns.push("events/**/*.txt".into());
    patterns.push("history/countries/**/*.txt".into());
    patterns.push("history/states/**/*.txt".into());
    patterns.extend(under(&roots.states, "**/*.txt"));
    patterns.extend(under(&roots.map, "**/*.map"));
    patterns.extend(under(&roots.map, "**/*.csv"));
    patterns.extend(under(&roots.map, "**/strategicregions/**/*.txt"));
    patterns.extend(under(&roots.map, "**/supply_nodes.txt"));
    patterns.extend(under(&roots.map, "**/railways.txt"));
    patterns.extend(under(&roots.interface, "**/*.{gui,gfx}"));
    patterns.extend(under(&roots.gfx, "**/*.gfx"));
    patterns.extend(english_localisation(&roots.localisation));
    patterns.sort_by(|left, right| compare_code_units(left, right));
    patterns.dedup();
    patterns
}

fn root_kind(name: &str) -> Option<RootKind> {
    match name {
        "game" => Some(RootKind::Game),
        "dlc" => Some(RootKind::Dlc),
        "dependency" => Some(RootKind::Dependency),
        "mod" => Some(RootKind::Mod),
        "fixture" => Some(RootKind::Fixture),
        _ => None,
    }
}

/// The scan roots of the workspace: `game`, `dlc`, `dependency`, `mod` and `fixture` roots.
pub fn scan_roots(workspace: &ToolWorkspace) -> Outcome<Vec<Root>> {
    let list = workspace
        .extra
        .get("roots")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::new("invalid_request", "the tool request's workspace lists no roots"))?;
    let mut roots = Vec::new();
    for entry in list {
        let Some(kind) = entry.get("kind").and_then(Value::as_str).and_then(root_kind) else { continue };
        let path = entry.get("path").and_then(Value::as_str).ok_or_else(|| ServiceError::new("invalid_request", "a workspace root has no path"))?;
        roots.push(Root {
            kind,
            path: PathBuf::from(path),
            load_order: entry.get("loadOrder").and_then(Value::as_i64).unwrap_or(0),
            label: entry.get("label").and_then(Value::as_str).map(str::to_string),
            replace_paths: entry
                .get("replacePaths")
                .and_then(Value::as_array)
                .map(|paths| paths.iter().filter_map(|path| path.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
        });
    }
    roots.sort_by(|left, right| {
        left.load_order.cmp(&right.load_order).then_with(|| compare_code_units(&left.path.to_string_lossy(), &right.path.to_string_lossy()))
    });
    Ok(roots)
}

/// The scan ceilings: the server's, when the request carries them (`limits`), else the defaults.
pub fn scan_limits(extra: &serde_json::Map<String, Value>) -> Limits {
    let mut limits = Limits::default();
    if let Some(configured) = extra.get("scanLimits") {
        let read = |key: &str| configured.get(key).and_then(Value::as_u64);
        limits.max_files = read("maxFiles").unwrap_or(limits.max_files);
        limits.max_bytes = read("maxBytes").unwrap_or(limits.max_bytes);
        limits.max_file_bytes = read("maxFileBytes").unwrap_or(limits.max_file_bytes);
    }
    limits
}
