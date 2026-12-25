//! Which files the focus tools read and what one focus source holds.
//!
//! Ported from `src/hoi4_agent_tools/focus/tool-support.ts`.

use std::collections::{BTreeSet, HashSet};

use hoi4_core::canonical::compare_code_units;
use hoi4_core::diagnostics::{Diagnostic, Severity};
use hoi4_core::files::ScannedFile;
use serde_json::{Value, json};

use crate::error::ServiceError;
use crate::importer::{
    FocusImportOptions, ReferenceCatalog, import_continuous_focus_palettes, import_focus_trees, link_continuous_focus_palettes, with_source,
};
use crate::lint::FocusLintIndex;
use crate::model::{ContinuousFocusPalettePlan, FocusImportResult, FocusTreePlan};
use crate::planning::{FocusPlanningSidecar, enrich_focus_plan_from_sidecar, focus_planning_sidecar_path, parse_focus_planning_sidecar};
use crate::tool::sources::FocusSources;

/// The lint's view of the shared index.
pub struct LintIndex<'a>(pub &'a dyn FocusSources);

impl FocusLintIndex for LintIndex<'_> {
    fn has_symbol(&self, kind: &str, id: &str) -> bool {
        self.0.symbol(kind, id).is_some()
    }

    fn has_skipped_source_for_kind(&self, kind: &str) -> bool {
        self.0.has_skipped_source_for_kind(kind)
    }
}

fn normalized_root(value: &str) -> String {
    let forward = value.replace('\\', "/");
    forward.strip_prefix("./").unwrap_or(&forward).trim_end_matches('/').to_lowercase()
}

pub fn under_configured_root(relative_path: &str, roots: &[String]) -> bool {
    let candidate = relative_path.replace('\\', "/").to_lowercase();
    roots.iter().any(|root| {
        let normalized = normalized_root(root);
        candidate.strip_prefix(&normalized).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// The globs one focus scan reads, from the configured focus, interface, gfx and localisation
/// folders (`focusDomainScanPatterns` of `core/domain-scan-patterns.ts`).
pub fn focus_scan_patterns(focus: &[String], interface: &[String], gfx: &[String], localisation: &[String]) -> Vec<String> {
    let under = |roots: &[String], glob: &str| -> Vec<String> {
        roots
            .iter()
            .map(|root| {
                let forward = root.replace('\\', "/");
                format!("{}/{glob}", forward.strip_suffix('/').unwrap_or(&forward))
            })
            .collect()
    };
    let mut patterns = under(focus, "**/*.txt");
    patterns.extend(under(focus, "**/*.focus-plan.json"));
    patterns.extend(
        [
            "common/continuous_focus/**/*.txt",
            "common/decisions/**/*.txt",
            "common/ideas/**/*.txt",
            "common/characters/**/*.txt",
            "common/scripted_effects/**/*.txt",
            "common/scripted_triggers/**/*.txt",
            "common/script_constants/**/*.txt",
            "common/mtth/**/*.txt",
            "events/**/*.txt",
        ]
        .map(String::from),
    );
    patterns.extend(under(interface, "**/*.gfx"));
    patterns.extend(under(gfx, "**/*.gfx"));
    patterns.extend(under(localisation, "english/**/*.{yml,yaml}"));
    patterns.extend(under(localisation, "*.{yml,yaml}"));
    sorted_paths(patterns)
}

pub fn active_focus_files<'a>(sources: &'a dyn FocusSources, focus_roots: &[String]) -> Vec<&'a ScannedFile> {
    sources
        .files()
        .into_iter()
        .filter(|file| {
            file.shadowed_by.is_none() && under_configured_root(&file.relative_path, focus_roots) && file.relative_path.to_lowercase().ends_with(".txt")
        })
        .collect()
}

pub fn active_continuous_focus_files(sources: &dyn FocusSources) -> Vec<&ScannedFile> {
    sources
        .files()
        .into_iter()
        .filter(|file| {
            let path = file.relative_path.replace('\\', "/").to_lowercase();
            file.shadowed_by.is_none() && path.starts_with("common/continuous_focus/") && path.ends_with(".txt")
        })
        .collect()
}

/// The palettes and diagnostics of every active continuous focus file.
pub fn continuous_palettes(sources: &dyn FocusSources) -> (Vec<ContinuousFocusPalettePlan>, Vec<Diagnostic>) {
    let mut palettes = Vec::new();
    let mut diagnostics = Vec::new();
    for file in active_continuous_focus_files(sources) {
        let imported = with_source(&file.bytes, &file.display_path, import_continuous_focus_palettes);
        palettes.extend(imported.continuous_focus_palettes);
        diagnostics.extend(imported.diagnostics);
    }
    (palettes, diagnostics)
}

/// The planning sidecar beside a focus file, parsed once.
pub struct Sidecar<'a> {
    pub file: &'a ScannedFile,
    pub sidecar: FocusPlanningSidecar,
}

pub fn active_sidecar<'a>(sources: &'a dyn FocusSources, focus_file: &ScannedFile) -> Result<Option<Sidecar<'a>>, ServiceError> {
    let relative_path = focus_planning_sidecar_path(&focus_file.relative_path).to_lowercase();
    let found = sources.files().into_iter().find(|candidate| candidate.shadowed_by.is_none() && candidate.relative_path.to_lowercase() == relative_path);
    let Some(file) = found else { return Ok(None) };
    Ok(Some(Sidecar { file, sidecar: parse_focus_planning_sidecar(&file.bytes)? }))
}

pub fn import_focus_file(
    file: &ScannedFile,
    sidecar: Option<&Sidecar>,
    palettes: &[ContinuousFocusPalettePlan],
    options: &FocusImportOptions,
) -> FocusImportResult {
    let mut imported = with_source(&file.bytes, &file.display_path, |source| import_focus_trees(source, options));
    let plans = std::mem::take(&mut imported.plans);
    for plan in plans {
        let plan: FocusTreePlan = match sidecar {
            Some(found) => {
                let enriched = enrich_focus_plan_from_sidecar(&plan, &found.sidecar);
                imported.diagnostics.extend(enriched.diagnostics);
                enriched.plan
            }
            None => plan,
        };
        imported.plans.push(link_continuous_focus_palettes(&plan, palettes));
    }
    imported
}

/// The identifiers of every decision, event, idea and helper in the game and the mod. Build it once
/// per call.
pub fn reference_catalog(sources: &dyn FocusSources) -> ReferenceCatalog {
    let identifiers = |kind: &str| -> HashSet<String> { sources.symbol_ids(kind).into_iter().collect() };
    ReferenceCatalog {
        decision: identifiers("decision"),
        decision_category: identifiers("decision_category"),
        event: identifiers("event"),
        idea: identifiers("idea"),
        leader: identifiers("leader"),
        formable: identifiers("formable"),
        helper: identifiers("scripted_effect"),
    }
}

pub fn validation_from_diagnostics(diagnostics: &[Diagnostic]) -> (bool, Value) {
    let blocking = diagnostics.iter().filter(|d| matches!(d.severity, Severity::Error | Severity::Blocker)).count();
    let message = if blocking == 0 {
        "Structure ok: focus source, references, prerequisites and positions have no blocking diagnostics. This is not a layout verdict".to_string()
    } else {
        format!("{blocking} blocking focus diagnostics")
    };
    (blocking == 0, json!({ "id": "focus-diagnostics", "passed": blocking == 0, "message": message }))
}

/// Sorted, without repeats, in the TypeScript string order.
pub fn sorted_paths(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let unique: BTreeSet<String> = paths.into_iter().collect();
    let mut sorted: Vec<String> = unique.into_iter().collect();
    sorted.sort_by(|left, right| compare_code_units(left, right));
    sorted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_covers_itself_and_its_folders() {
        let roots = vec!["./common\\national_focus/".to_string()];
        assert!(under_configured_root("common/National_Focus/a.txt", &roots));
        assert!(under_configured_root("common/national_focus", &roots));
        assert!(!under_configured_root("common/national_focus_extra/a.txt", &roots));
    }
}
