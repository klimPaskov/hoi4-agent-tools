//! The scan request of `mod_index` and `source_lookup`: the workspace's source roots, the glob
//! patterns of the shared scan and its ceilings.
//!
//! Adapted from `modIndexEngineRequest` in `src/hoi4_agent_tools/reference/mod-index.ts` and
//! `defaultPatterns` in `src/hoi4_agent_tools/core/engine.ts`.

use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::{Limits, Root, RootKind};
use serde_json::{Map, Value, json};

use crate::util::compare_code_units;

/// The roots the shared scan reads; artifacts and caches are never sources (`SOURCE_ROOT_KINDS`).
pub const SOURCE_ROOT_KINDS: [&str; 5] = ["game", "dlc", "dependency", "mod", "fixture"];

const DEFAULT_SCAN_MAX_FILES: u64 = 100_000;
const DEFAULT_SCAN_MAX_BYTES: u64 = 268_435_456;
const DEFAULT_SCAN_MAX_FILE_BYTES: u64 = 67_108_864;

/// `under(roots, glob)`.
fn under(roots: &[String], glob: &str) -> Vec<String> {
    roots
        .iter()
        .map(|root| {
            let slashed = root.replace('\\', "/");
            let trimmed = slashed.strip_suffix('/').unwrap_or(&slashed);
            format!("{trimmed}/{glob}")
        })
        .collect()
}

fn registration_roots(workspace: &ToolWorkspace, name: &str, default: &[&str]) -> Vec<String> {
    workspace
        .extra
        .get("registration")
        .and_then(|registration| registration.get("roots"))
        .and_then(|roots| roots.get(name))
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_else(|| default.iter().map(|root| (*root).to_owned()).collect())
}

/// The glob patterns of the shared scan, relative to each root (`defaultPatterns`).
pub fn default_patterns(workspace: &ToolWorkspace) -> Vec<String> {
    let focus = registration_roots(workspace, "focus", &["common/national_focus"]);
    let scripted_gui = registration_roots(workspace, "scriptedGui", &["common/scripted_guis"]);
    let states = registration_roots(workspace, "states", &["history/states"]);
    let map = registration_roots(workspace, "map", &["map"]);
    let interface = registration_roots(workspace, "interface", &["interface"]);
    let gfx = registration_roots(workspace, "gfx", &["gfx"]);
    let localisation = registration_roots(workspace, "localisation", &["localisation", "localisation_synced"]);
    let mut patterns: Vec<String> = Vec::new();
    patterns.extend(under(&focus, "**/*.txt"));
    patterns.extend(under(&focus, "**/*.focus-plan.json"));
    patterns.push("common/continuous_focus/**/*.txt".into());
    patterns.extend(under(&scripted_gui, "**/*.txt"));
    for fixed in [
        "common/decisions/**/*.txt",
        "common/ideas/**/*.txt",
        "common/characters/**/*.txt",
        "common/scripted_effects/**/*.txt",
        "common/scripted_triggers/**/*.txt",
        "common/script_constants/**/*.txt",
        "common/mtth/**/*.txt",
        "common/ai_strategy/**/*.txt",
        "common/ai_strategy_plans/**/*.txt",
        "common/ai_focuses/**/*.txt",
        "common/on_actions/**/*.txt",
        "common/operations/**/*.txt",
        "common/raids/**/*.txt",
        "common/bop/**/*.txt",
        "common/resistance_compliance_modifiers/**/*.txt",
        "common/special_projects/**/*.txt",
        "common/technologies/**/*.txt",
        "common/technology_tags/**/*.txt",
        "common/technology_sharing/**/*.txt",
        "common/doctrines/**/*.txt",
        "common/units/**/*.txt",
        "common/unit_tags/**/*.txt",
        "common/buildings/**/*.txt",
        "common/abilities/**/*.txt",
        "common/combat_tactics.txt",
        "events/**/*.txt",
        "history/countries/**/*.txt",
        "history/states/**/*.txt",
    ] {
        patterns.push(fixed.into());
    }
    patterns.extend(under(&states, "**/*.txt"));
    patterns.extend(under(&map, "**/*.map"));
    patterns.extend(under(&map, "**/*.csv"));
    patterns.extend(under(&map, "**/strategicregions/**/*.txt"));
    patterns.extend(under(&map, "**/supply_nodes.txt"));
    patterns.extend(under(&map, "**/railways.txt"));
    patterns.extend(under(&interface, "**/*.{gui,gfx}"));
    patterns.extend(under(&gfx, "**/*.gfx"));
    patterns.extend(under(&localisation, "english/**/*.{yml,yaml}"));
    patterns.extend(under(&localisation, "*.{yml,yaml}"));
    patterns.sort_by(|left, right| compare_code_units(left, right));
    patterns.dedup();
    patterns
}

/// The server's scan ceilings; the workspace may carry the configured ones as `scanLimits`.
pub fn limits(workspace: &ToolWorkspace) -> Limits {
    let configured = workspace.extra.get("scanLimits");
    let read = |key: &str, default: u64| configured.and_then(|limits| limits.get(key)).and_then(Value::as_u64).unwrap_or(default);
    Limits {
        max_files: read("maxFiles", DEFAULT_SCAN_MAX_FILES),
        max_bytes: read("maxBytes", DEFAULT_SCAN_MAX_BYTES),
        max_file_bytes: read("maxFileBytes", DEFAULT_SCAN_MAX_FILE_BYTES),
    }
}

fn root_kind(name: &str) -> Option<RootKind> {
    match name {
        "mod" => Some(RootKind::Mod),
        "game" => Some(RootKind::Game),
        "dlc" => Some(RootKind::Dlc),
        "dependency" => Some(RootKind::Dependency),
        "fixture" => Some(RootKind::Fixture),
        _ => None,
    }
}

/// The resolved roots of the workspace whose kind is in `kinds`, as the engine reads them.
pub fn roots(workspace: &ToolWorkspace, kinds: &[&str]) -> Vec<Root> {
    let Some(list) = workspace.extra.get("roots").and_then(Value::as_array) else { return Vec::new() };
    list.iter()
        .filter_map(|root| {
            let kind = root.get("kind")?.as_str()?;
            if !kinds.contains(&kind) {
                return None;
            }
            Some(Root {
                kind: root_kind(kind)?,
                path: std::path::PathBuf::from(root.get("path")?.as_str()?),
                load_order: root.get("loadOrder")?.as_i64()?,
                label: root.get("label").and_then(Value::as_str).map(str::to_owned),
                replace_paths: root
                    .get("replacePaths")
                    .and_then(Value::as_array)
                    .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// The same request as JSON, for the engine commands that take one (`schema` is added by the caller).
pub fn roots_json(workspace: &ToolWorkspace, kinds: &[&str]) -> Vec<Value> {
    let Some(list) = workspace.extra.get("roots").and_then(Value::as_array) else { return Vec::new() };
    list.iter()
        .filter(|root| root.get("kind").and_then(Value::as_str).is_some_and(|kind| kinds.contains(&kind)))
        .map(|root| {
            let mut entry = Map::new();
            for key in ["kind", "path", "loadOrder", "label"] {
                if let Some(value) = root.get(key) {
                    entry.insert(key.into(), value.clone());
                }
            }
            entry.insert("replacePaths".into(), root.get("replacePaths").cloned().unwrap_or_else(|| json!([])));
            Value::Object(entry)
        })
        .collect()
}

/// `modIndexEngineRequest`: the roots of `kinds`, the patterns and the ceilings.
pub fn engine_request(workspace: &ToolWorkspace, schema: &str, kinds: &[&str], patterns: Option<Vec<String>>) -> Map<String, Value> {
    let limits = limits(workspace);
    let mut request = Map::new();
    request.insert("schema".into(), json!(schema));
    request.insert("roots".into(), Value::Array(roots_json(workspace, kinds)));
    request.insert("patterns".into(), json!(patterns.unwrap_or_else(|| default_patterns(workspace))));
    request.insert("limits".into(), json!({ "maxFiles": limits.max_files, "maxBytes": limits.max_bytes, "maxFileBytes": limits.max_file_bytes }));
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> ToolWorkspace {
        serde_json::from_value(json!({
            "id": "w", "name": "W", "modRoot": "/m", "artifactRoot": "/a", "cacheRoot": "/c", "writeEnabled": true,
            "workspaceIdentity": "i", "ownerIdentity": "o",
            "registration": { "kind": "mod", "roots": { "localisation": ["localisation"], "focus": ["common/national_focus/"], "map": ["map"], "interface": ["interface"], "gfx": ["gfx"], "scriptedGui": ["common/scripted_guis"], "states": ["history/states"] } },
            "roots": [
                { "kind": "game", "path": "/g", "loadOrder": 0, "replacePaths": [] },
                { "kind": "artifact", "path": "/a", "loadOrder": 9, "replacePaths": [] },
                { "kind": "mod", "path": "/m", "loadOrder": 2, "replacePaths": ["events"] }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn the_default_patterns_follow_the_registered_folders_in_code_unit_order() {
        let patterns = default_patterns(&workspace());
        assert!(patterns.contains(&"common/national_focus/**/*.txt".to_owned()));
        assert!(patterns.contains(&"localisation/english/**/*.{yml,yaml}".to_owned()));
        let mut sorted = patterns.clone();
        sorted.sort_by(|a, b| compare_code_units(a, b));
        assert_eq!(patterns, sorted);
    }

    #[test]
    fn only_source_roots_are_scanned() {
        let roots = roots(&workspace(), &SOURCE_ROOT_KINDS);
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[1].replace_paths, vec!["events".to_owned()]);
    }
}
