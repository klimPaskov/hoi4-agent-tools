//! The glob patterns of the scans the health tools make.
//!
//! Ported from `defaultPatterns` in `src/hoi4_agent_tools/core/engine.ts` and from
//! `fileCheckPatterns`, `implicitTriggerSources` and `identifierKinds` in
//! `reference/operations.ts` (packet at5-health). The reference packet's mod index needs the same
//! `defaultPatterns`; the two copies are meant to be merged once both packets land.

use hoi4_core::canonical::compare_code_units;

use crate::view::View;

/// Database folders whose entry names are trigger keys: `<folder> = { <name> = { ... } }` in each
/// file, checked as the documented generic trigger.
pub const IMPLICIT_TRIGGER_SOURCES: [(&str, &str); 3] =
    [("buildings", "building_count_trigger"), ("ideologies", "ideology_support_trigger"), ("resources", "resource_count_trigger")];

fn under(roots: &[String], glob: &str) -> Vec<String> {
    roots.iter().map(|root| format!("{}/{glob}", root.replace('\\', "/").trim_end_matches('/'))).collect()
}

fn english_localisation(roots: &[String]) -> Vec<String> {
    let mut found = under(roots, "english/**/*.{yml,yaml}");
    found.extend(under(roots, "*.{yml,yaml}"));
    found
}

/// The patterns of the shared scan, relative to each root.
pub fn default_patterns(view: &View) -> Vec<String> {
    let roots = &view.registration_roots;
    let mut all: Vec<String> = Vec::new();
    all.extend(under(&roots.focus, "**/*.txt"));
    all.extend(under(&roots.focus, "**/*.focus-plan.json"));
    all.push("common/continuous_focus/**/*.txt".into());
    all.extend(under(&roots.scripted_gui, "**/*.txt"));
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
        all.push(fixed.to_string());
    }
    all.extend(under(&roots.states, "**/*.txt"));
    all.extend(under(&roots.map, "**/*.map"));
    all.extend(under(&roots.map, "**/*.csv"));
    all.extend(under(&roots.map, "**/strategicregions/**/*.txt"));
    all.extend(under(&roots.map, "**/supply_nodes.txt"));
    all.extend(under(&roots.map, "**/railways.txt"));
    all.extend(under(&roots.interface, "**/*.{gui,gfx}"));
    all.extend(under(&roots.gfx, "**/*.gfx"));
    all.extend(english_localisation(&roots.localisation));
    let mut seen = std::collections::HashSet::new();
    all.retain(|pattern| seen.insert(pattern.clone()));
    all.sort_by(|a, b| compare_code_units(a, b));
    all
}

/// The families file mode checks, the helpers and databases it resolves, and localisation.
pub fn file_check_patterns() -> Vec<String> {
    let mut patterns: Vec<String> = [
        "events/**/*.txt",
        "common/decisions/**/*.txt",
        "common/national_focus/**/*.txt",
        "common/on_actions/**/*.txt",
        "common/scripted_effects/**/*.txt",
        "common/scripted_triggers/**/*.txt",
    ]
    .iter()
    .map(|p| (*p).to_string())
    .collect();
    patterns.extend(IMPLICIT_TRIGGER_SOURCES.iter().map(|(folder, _)| format!("common/{folder}/*.txt")));
    for tail in [
        "localisation/**/*_l_english.yml",
        "common/scripted_localisation/**/*.txt",
        "common/ideas/**/*.txt",
        "common/technologies/**/*.txt",
        "common/characters/**/*.txt",
    ] {
        patterns.push(tail.to_string());
    }
    patterns
}

/// The scan folder of a path the file check could not find, so the folder family of every layer
/// is scanned. `None` when the path cannot name a file below a root.
pub fn locate_patterns(view: &View, requested: &str) -> Option<Vec<String>> {
    let mut relative = requested.replace('\\', "/");
    if let Some(stripped) = relative.strip_prefix("./") {
        relative = stripped.to_string();
    }
    if crate::paths::is_absolute(requested) {
        let absolute = crate::paths::resolve(requested, ".");
        let root = view.roots.iter().find(|root| crate::paths::below(&root.path.to_string_lossy(), &absolute))?;
        let base = crate::paths::resolve(&root.path.to_string_lossy(), ".");
        relative = absolute.strip_prefix(&base)?.trim_start_matches('/').to_string();
    } else if let Some(split) = relative.find(':') {
        let label = &relative[..split];
        let rest = &relative[split + 1..];
        if !label.is_empty()
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
            && !rest.is_empty()
            && !rest.starts_with('/')
        {
            relative = rest.to_string();
        }
    }
    let name = relative.rsplit('/').next().unwrap_or("");
    let extension = match name.rfind('.') {
        Some(0) | None => "",
        Some(at) => &name[at..],
    };
    let directory = match relative.rfind('/') {
        Some(at) => &relative[..at],
        None => ".",
    };
    if relative.is_empty() || extension.is_empty() || relative.chars().any(|c| "*?[]{}!".contains(c)) || relative.split('/').any(|part| part == "..") {
        return None;
    }
    Some(vec![if directory == "." { format!("*{extension}") } else { format!("{directory}/**/*{extension}") }])
}
