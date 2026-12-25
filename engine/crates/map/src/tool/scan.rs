//! The source files a map tool reads, scanned from the tool's workspace.
//!
//! Ported from `src/hoi4_agent_tools/map/service.ts` (`scanSources`, `defaultMapPatterns`,
//! `sourceTextPatterns`, `provinceBitmapPatterns`, the bitmap selector lists) at commit
//! `b55a8aad`. The file walk is the engine's port of the TypeScript workspace scanner
//! (`hoi4_engine::symbol_index::scan`, ADR 0085): the same roots in load order, the same
//! `replace_path` rule and the same shadowing. The roots are the ones the server resolved and
//! checked (`ToolWorkspace`); this module never widens them.

use std::collections::{BTreeSet, HashMap, HashSet};

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use hoi4_core::files::{RootKind, ScannedFile};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::scan::{self as walk, Limits, Patterns, Root};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::model::{MapError, SourceRoots};
use crate::parse::records;
use crate::parse::script::with_script;

/// `WORLD_OUTPUT_MANIFEST` of `world-outputs.ts`.
pub const WORLD_OUTPUT_MANIFEST: &str = ".hoi4-agent-world.json";

/// `PROVINCE_BITMAP_SELECTORS`.
pub const PROVINCE_BITMAP_SELECTORS: &[(&str, &str)] = &[("provinces", "provinces.bmp"), ("heightmap", "heightmap.bmp")];
/// `BORDER_BITMAP_SELECTORS`: border quality also reads the river and terrain bitmaps.
pub const BORDER_BITMAP_SELECTORS: &[(&str, &str)] =
    &[("provinces", "provinces.bmp"), ("heightmap", "heightmap.bmp"), ("rivers", "rivers.bmp"), ("terrain", "terrain.bmp")];
/// `APPEARANCE_BITMAP_SELECTORS`.
pub const APPEARANCE_BITMAP_SELECTORS: &[(&str, &str)] = &[("terrain", "terrain.bmp"), ("rivers", "rivers.bmp"), ("tree_definition", "trees.bmp")];

/// `MAP_REFERENCE_SCRIPT_PATTERNS` of `references.ts`.
pub const MAP_REFERENCE_SCRIPT_PATTERNS: &[&str] = &[
    "events/**/*.txt",
    "common/national_focus/**/*.txt",
    "common/decisions/**/*.txt",
    "common/scripted_effects/**/*.txt",
    "common/scripted_triggers/**/*.txt",
    "common/on_actions/**/*.txt",
    "common/ideas/**/*.txt",
    "common/characters/**/*.txt",
    "common/ai_strategy/**/*.txt",
    "common/ai_areas/**/*.txt",
    "history/countries/**/*.txt",
    "history/units/**/*.txt",
    "common/country_tags/*.txt",
];

/// One root of the resolved workspace (`ResolvedRoot`).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolvedRoot {
    kind: String,
    path: String,
    load_order: i64,
    #[serde(default)]
    replace_paths: Vec<String>,
    #[serde(default)]
    label: Option<String>,
}

/// The workspace a map scan walks: its source roots and the map, state and localisation folders
/// its registration configures.
pub struct MapWorkspace {
    roots: Vec<Root>,
    pub source_roots: SourceRoots,
    pub limits: Limits,
}

fn invalid(message: impl Into<String>) -> MapError {
    MapError::plain("MAP_ENGINE_REQUEST_INVALID", message)
}

fn walk_kind(kind: &str) -> Option<walk::RootKind> {
    match kind {
        "game" => Some(walk::RootKind::Game),
        "dlc" => Some(walk::RootKind::Dlc),
        "dependency" => Some(walk::RootKind::Dependency),
        "mod" => Some(walk::RootKind::Mod),
        "fixture" => Some(walk::RootKind::Fixture),
        _ => None,
    }
}

fn core_kind(kind: walk::RootKind) -> RootKind {
    match kind {
        walk::RootKind::Game => RootKind::Game,
        walk::RootKind::Dlc => RootKind::Dlc,
        walk::RootKind::Dependency => RootKind::Dependency,
        walk::RootKind::Mod => RootKind::Mod,
        walk::RootKind::Fixture => RootKind::Fixture,
    }
}

fn string_list(value: Option<&Value>, fallback: &[&str]) -> Vec<String> {
    match value.and_then(Value::as_array) {
        Some(items) => items.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        None => fallback.iter().map(|s| (*s).to_string()).collect(),
    }
}

impl MapWorkspace {
    /// The scan roots and source folders of a resolved workspace. The roots come from its
    /// `roots` field (kept in `ToolWorkspace::extra`), the folders from `registration.roots`.
    pub fn from_tool(workspace: &ToolWorkspace, limits: Option<Limits>) -> Result<Self, MapError> {
        let roots_value = workspace.extra.get("roots").ok_or_else(|| invalid("the workspace has no roots"))?;
        let resolved: Vec<ResolvedRoot> = serde_json::from_value(roots_value.clone()).map_err(|e| invalid(format!("invalid workspace roots: {e}")))?;
        let mut roots = Vec::new();
        for root in resolved {
            // Only source roots are scanned (`WorkspaceScanner.scan`); artifact and cache roots never.
            let Some(kind) = walk_kind(&root.kind) else { continue };
            roots.push(Root { kind, path: root.path.into(), load_order: root.load_order, label: root.label, replace_paths: root.replace_paths });
        }
        let configured = workspace.extra.get("registration").and_then(|r| r.get("roots"));
        let source_roots = SourceRoots {
            map: string_list(configured.and_then(|r| r.get("map")), &["map"]),
            states: string_list(configured.and_then(|r| r.get("states")), &["history/states"]),
            localisation: string_list(configured.and_then(|r| r.get("localisation")), &["localisation", "localisation_synced"]),
        };
        Ok(Self { roots, source_roots, limits: limits.unwrap_or_default() })
    }

    /// The files the patterns select, in scan order, without reading them.
    pub fn find_files(&self, patterns: &[String]) -> Result<Vec<FoundFile>, MapError> {
        let compiled = Patterns::compile(patterns).map_err(|e| MapError::plain(e.code, e.message))?;
        let found = walk::scan(&self.roots, &compiled, self.limits).map_err(|e| MapError::plain(e.code, e.message))?;
        Ok(found
            .into_iter()
            .map(|file| FoundFile {
                display_path: file.display,
                relative_path: file.relative,
                absolute_path: file.absolute.to_string_lossy().into_owned(),
                load_order: file.load_order,
                shadowed: file.shadowed_by.is_some(),
            })
            .collect())
    }

    /// `engine.scanFiles`: the files the patterns select in the roots of the given kinds (all
    /// source roots when `kinds` is `None`), with their bytes and SHA-256.
    pub fn scan_files(&self, patterns: &[String], kinds: Option<&[walk::RootKind]>) -> Result<Vec<ScannedFile>, MapError> {
        let roots: Vec<Root> = self.roots.iter().filter(|root| kinds.is_none_or(|kinds| kinds.contains(&root.kind))).cloned().collect();
        let compiled = Patterns::compile(patterns).map_err(|e| MapError::plain(e.code, e.message))?;
        let found = walk::scan(&roots, &compiled, self.limits).map_err(|e| MapError::plain(e.code, e.message))?;
        let displays: Vec<String> = found.iter().map(|f| f.display.clone()).collect();
        let mut files = Vec::with_capacity(found.len());
        for file in found {
            let bytes = std::fs::read(&file.absolute)
                .map_err(|e| MapError::new("SOURCE_READ_FAILED", format!("cannot read {}: {e}", file.display), json!({ "path": file.display })))?;
            files.push(ScannedFile {
                absolute_path: file.absolute.to_string_lossy().into_owned(),
                display_path: file.display.clone(),
                relative_path: file.relative,
                root_kind: core_kind(file.kind),
                load_order: u32::try_from(file.load_order.max(0)).unwrap_or(u32::MAX),
                size: bytes.len() as u64,
                modified_ms: 0,
                sha256: sha256_hex(&bytes),
                bytes,
                shadowed_by: file.shadowed_by.map(|i| displays[i].clone()),
            });
        }
        Ok(files)
    }
}

/// One file of [`MapWorkspace::find_files`].
#[derive(Clone, Debug)]
pub struct FoundFile {
    pub display_path: String,
    pub relative_path: String,
    pub absolute_path: String,
    pub load_order: i64,
    pub shadowed: bool,
}

/// `normalizeSourceRoot`.
pub fn normalize_source_root(value: &str) -> String {
    let value = value.replace('\\', "/");
    let value = value.strip_prefix("./").unwrap_or(&value);
    value.strip_suffix('/').unwrap_or(value).to_string()
}

/// `defaultMapPatterns`.
pub fn default_map_patterns(roots: &SourceRoots) -> Vec<String> {
    roots.map.iter().map(|root| format!("{}/default.map", normalize_source_root(root))).collect()
}

/// `sourceTextPatterns`.
pub fn source_text_patterns(roots: &SourceRoots) -> Vec<String> {
    let mut patterns: Vec<String> = ["common/bookmarks/**/*.txt", "common/terrain/*.txt", "common/buildings/*.txt", "descriptor.mod", WORLD_OUTPUT_MANIFEST]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for root in &roots.map {
        let normalized = normalize_source_root(root);
        for extension in ["map", "csv", "txt"] {
            patterns.push(format!("{normalized}/**/*.{extension}"));
        }
    }
    for root in &roots.states {
        patterns.push(format!("{}/**/*.txt", normalize_source_root(root)));
    }
    for root in &roots.localisation {
        let normalized = normalize_source_root(root);
        patterns.push(format!("{normalized}/english/**/*.{{yml,yaml}}"));
        patterns.push(format!("{normalized}/replace/**/*.{{yml,yaml}}"));
        patterns.push(format!("{normalized}/*.{{yml,yaml}}"));
    }
    patterns
}

fn selector_value(file: &ScannedFile, key: &str, fallback: &str) -> Result<String, MapError> {
    let selectors = with_script(&file.bytes, &file.display_path, |s| {
        records::read_selectors(s, (&file.display_path, &file.relative_path, crate::model::root_kind_name(file.root_kind), file.load_order))
    });
    records::default_map_selector(Some(&selectors), key, fallback)
}

/// `path.posix.normalize` for a relative path without `..` segments.
fn posix_normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if joined.is_empty() { ".".into() } else { joined }
}

/// Characters `escapeFileGlob` escapes. The engine's pattern syntax has no escapes, so a bitmap
/// name holding one is refused rather than matched loosely.
fn has_glob_syntax(path: &str) -> bool {
    path.chars().any(|c| matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '(' | ')' | '!' | '+' | '@' | '\\'))
}

/// `provinceBitmapPatterns`: the province bitmap and the other selected bitmaps under every map
/// root, by the active `default.map`'s selectors and every other `default.map`'s.
pub fn province_bitmap_patterns(default_maps: &[ScannedFile], map_roots: &[String], selectors: &[(&str, &str)]) -> Result<Vec<String>, MapError> {
    let active_by_path: HashMap<String, &ScannedFile> =
        default_maps.iter().filter(|f| f.shadowed_by.is_none()).map(|f| (f.relative_path.replace('\\', "/").to_lowercase(), f)).collect();
    let mut names: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |name: String, names: &mut Vec<String>| {
        if seen.insert(name.clone()) {
            names.push(name);
        }
    };
    for (selector, fallback) in selectors {
        let mut active_name = (*fallback).to_string();
        for root in map_roots {
            let relative = format!("{}/default.map", normalize_source_root(root)).to_lowercase();
            let Some(active) = active_by_path.get(&relative) else { continue };
            active_name = selector_value(active, selector, &active_name)?;
            break;
        }
        add(active_name.clone(), &mut names);
        for file in default_maps {
            add(selector_value(file, selector, &active_name)?, &mut names);
        }
    }
    let mut patterns = BTreeSet::new();
    for root in map_roots {
        let normalized_root = normalize_source_root(root);
        for name in &names {
            let candidate = name.replace('\\', "/");
            let windows_absolute = name.len() >= 2 && name.as_bytes()[1] == b':' || name.starts_with('\\');
            if candidate.trim().is_empty()
                || candidate.contains('\0')
                || candidate.contains(':')
                || candidate.starts_with('/')
                || windows_absolute
                || candidate.split('/').any(|s| s == "..")
            {
                continue;
            }
            let normalized_name = posix_normalize(&candidate);
            if normalized_name == "." || normalized_name.is_empty() {
                continue;
            }
            let selected = posix_normalize(&format!("{normalized_root}/{normalized_name}"));
            if selected != normalized_root && !selected.starts_with(&format!("{normalized_root}/")) {
                continue;
            }
            if has_glob_syntax(&selected) {
                return Err(MapError::new(
                    "SCAN_PATTERN_UNSUPPORTED",
                    format!("The map selector names a bitmap whose name the scan cannot match literally: {selected}"),
                    json!({ "path": selected }),
                ));
            }
            patterns.insert(selected);
        }
    }
    let mut sorted: Vec<String> = patterns.into_iter().collect();
    sorted.sort_by(|a, b| compare_code_units(a, b));
    Ok(sorted)
}

/// What a map scan reads besides the base files (`scanSources` flags).
#[derive(Clone, Copy, Debug, Default)]
pub struct ScanParts {
    pub external_script_references: bool,
    pub border_inputs: bool,
    /// The bitmaps and colour maps appearance validation reads; implies the border bitmaps.
    pub appearance: bool,
}

/// The files of one scan.
pub struct ScannedSources {
    /// Every file once, in load order and then display path order.
    pub files: Vec<ScannedFile>,
    /// Display paths of the files a base scan would not have read: the baseline fingerprint is
    /// taken without them (`baselineFingerprint` of `service.ts`).
    pub beyond_base: HashSet<String>,
}

impl ScannedSources {
    /// The files of a base scan, without a second walk.
    pub fn base_files(&self) -> impl Iterator<Item = &ScannedFile> {
        self.files.iter().filter(|file| !self.beyond_base.contains(&file.display_path))
    }
}

/// `scanSources`, for the parts the inspect tool uses: the base files, the bitmaps the selectors
/// name, the entity locators of the mod, the scripts that may name map entities and the
/// appearance files of the mod.
pub fn scan_sources(workspace: &MapWorkspace, parts: ScanParts) -> Result<ScannedSources, MapError> {
    let roots = &workspace.source_roots;
    let default_maps = workspace.scan_files(&default_map_patterns(roots), None)?;
    let base_bitmaps = province_bitmap_patterns(&default_maps, &roots.map, PROVINCE_BITMAP_SELECTORS)?;
    let bitmap_patterns = if parts.border_inputs || parts.appearance {
        province_bitmap_patterns(&default_maps, &roots.map, BORDER_BITMAP_SELECTORS)?
    } else {
        base_bitmaps.clone()
    };
    let border_only: HashSet<String> = bitmap_patterns.iter().filter(|p| !base_bitmaps.contains(p)).map(|p| p.to_lowercase()).collect();
    let mut content_patterns = source_text_patterns(roots);
    content_patterns.extend(bitmap_patterns);
    let content = workspace.scan_files(&content_patterns, None)?;
    let locators = workspace.scan_files(&["**/*.asset".to_string()], Some(&[walk::RootKind::Mod, walk::RootKind::Fixture]))?;
    let mut beyond_base: HashSet<String> =
        content.iter().filter(|f| border_only.contains(&f.relative_path.replace('\\', "/").to_lowercase())).map(|f| f.display_path.clone()).collect();
    let external = if parts.external_script_references {
        workspace.scan_files(&MAP_REFERENCE_SCRIPT_PATTERNS.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(), None)?
    } else {
        Vec::new()
    };
    let appearance = if parts.appearance {
        let mut patterns = province_bitmap_patterns(&default_maps, &roots.map, APPEARANCE_BITMAP_SELECTORS)?;
        for root in &roots.map {
            let normalized = normalize_source_root(root);
            patterns.push(format!("{normalized}/cities.bmp"));
            patterns.push(format!("{normalized}/world_normal.bmp"));
            patterns.push(format!("{normalized}/terrain/colormap_*.dds"));
        }
        let read: HashSet<&str> = content.iter().map(|f| f.display_path.as_str()).collect();
        let mut found = workspace.scan_files(&patterns, Some(&[walk::RootKind::Mod, walk::RootKind::Fixture]))?;
        found.retain(|f| !read.contains(f.display_path.as_str()));
        found
    } else {
        Vec::new()
    };
    beyond_base.extend(external.iter().chain(&appearance).map(|f| f.display_path.clone()));
    let mut files: Vec<ScannedFile> = Vec::with_capacity(content.len() + locators.len() + external.len() + appearance.len());
    files.extend(content);
    files.extend(locators);
    files.extend(external);
    files.extend(appearance);
    files.sort_by(|a, b| a.load_order.cmp(&b.load_order).then_with(|| compare_code_units(&a.display_path, &b.display_path)));
    Ok(ScannedSources { files, beyond_base })
}

/// The revision of a scan: `hashCanonical` of each file's display path, load order and SHA-256.
pub fn scan_revision(files: &[ScannedFile]) -> String {
    let entries: Vec<Value> = files.iter().map(|f| json!({ "displayPath": f.display_path, "loadOrder": f.load_order, "sha256": f.sha256 })).collect();
    hoi4_core::canonical::hash_canonical(&Value::Array(entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_patterns_follow_the_configured_roots() {
        let roots = SourceRoots { map: vec!["./map/".into()], states: vec!["history/states".into()], localisation: vec!["localisation".into()] };
        assert_eq!(default_map_patterns(&roots), ["map/default.map"]);
        let patterns = source_text_patterns(&roots);
        assert!(patterns.contains(&"map/**/*.csv".to_string()));
        assert!(patterns.contains(&"localisation/english/**/*.{yml,yaml}".to_string()));
        assert!(patterns.contains(&WORLD_OUTPUT_MANIFEST.to_string()));
    }

    #[test]
    fn normalizes_bitmap_names_inside_the_root() {
        assert_eq!(posix_normalize("map/./sub//provinces.bmp"), "map/sub/provinces.bmp");
        assert_eq!(normalize_source_root(".\\map\\"), "map");
        assert!(has_glob_syntax("map/prov[1].bmp"));
        assert!(!has_glob_syntax("map/provinces.bmp"));
    }
}
