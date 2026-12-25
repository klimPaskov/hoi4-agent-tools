//! Drift between a saved focus plan and the current source. Ported from
//! `src/hoi4_agent_tools/focus/drift.ts`.

use hoi4_core::canonical::sha256_hex;
use serde_json::json;

use crate::error::ServiceError;
use crate::importer::{FocusImportOptions, Source, import_continuous_focus_palettes, import_focus_trees};
use crate::model::{ContinuousFocusPalettePlan, FocusTreePlan, focus_plan_hash};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusDriftStatus {
    Clean,
    PlanChanged,
    SourceChangedFormatting,
    SourceChangedSemantically,
    Converged,
    Conflict,
    TargetMissing,
    TreeRemoved,
}

impl FocusDriftStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            FocusDriftStatus::Clean => "clean",
            FocusDriftStatus::PlanChanged => "plan_changed",
            FocusDriftStatus::SourceChangedFormatting => "source_changed_formatting",
            FocusDriftStatus::SourceChangedSemantically => "source_changed_semantically",
            FocusDriftStatus::Converged => "converged",
            FocusDriftStatus::Conflict => "conflict",
            FocusDriftStatus::TargetMissing => "target_missing",
            FocusDriftStatus::TreeRemoved => "tree_removed",
        }
    }
}

/// The drift of one plan; `P` is the plan type the current source imports to.
#[derive(Clone, Debug)]
pub struct DriftResult<P> {
    pub status: FocusDriftStatus,
    pub source_changed: bool,
    pub plan_changed: bool,
    pub requires_authority: bool,
    pub saved_plan_hash: String,
    pub current_plan_hash: String,
    pub imported_plan_hash: String,
    pub saved_source_hash: String,
    pub current_source_hash: String,
    pub current_source_plan: Option<P>,
}

pub type FocusDriftResult = DriftResult<FocusTreePlan>;
pub type ContinuousFocusDriftResult = DriftResult<ContinuousFocusPalettePlan>;

// The two sides of a drift, as `classifyDrift` of drift.ts takes them.
#[allow(clippy::too_many_arguments)]
fn classify<P>(
    saved_plan_hash: String,
    imported_plan_hash: &str,
    saved_source_hash: &str,
    current_source_hash: String,
    source_changed: bool,
    plan_changed: bool,
    current: Option<P>,
    hash_of: impl Fn(&P) -> String,
) -> DriftResult<P> {
    let Some(current_plan) = current else {
        return DriftResult {
            status: FocusDriftStatus::TreeRemoved,
            source_changed,
            plan_changed,
            requires_authority: true,
            saved_plan_hash,
            current_plan_hash: String::new(),
            imported_plan_hash: imported_plan_hash.to_string(),
            saved_source_hash: saved_source_hash.to_string(),
            current_source_hash,
            current_source_plan: None,
        };
    };
    let current_plan_hash = hash_of(&current_plan);
    let status = if !source_changed && !plan_changed {
        FocusDriftStatus::Clean
    } else if !source_changed {
        FocusDriftStatus::PlanChanged
    } else if !plan_changed && current_plan_hash == imported_plan_hash {
        FocusDriftStatus::SourceChangedFormatting
    } else if !plan_changed {
        FocusDriftStatus::SourceChangedSemantically
    } else if current_plan_hash == saved_plan_hash {
        FocusDriftStatus::Converged
    } else {
        FocusDriftStatus::Conflict
    };
    DriftResult {
        status,
        source_changed,
        plan_changed,
        requires_authority: source_changed && status != FocusDriftStatus::Converged,
        saved_plan_hash,
        current_plan_hash,
        imported_plan_hash: imported_plan_hash.to_string(),
        saved_source_hash: saved_source_hash.to_string(),
        current_source_hash,
        current_source_plan: Some(current_plan),
    }
}

pub fn detect_focus_drift(saved: &FocusTreePlan, current: &Source, options: &FocusImportOptions) -> FocusDriftResult {
    let current_source_hash = sha256_hex(current.bytes);
    let saved_plan_hash = focus_plan_hash(saved);
    let plan_changed = saved_plan_hash != saved.provenance.imported_plan_hash;
    let source_changed = current_source_hash != saved.provenance.source_hash;
    let mut imported = import_focus_trees(current, options).plans;
    let saved_offset = saved.source_location.as_ref().map(|l| l.start.offset);
    let position = imported
        .iter()
        .position(|plan| plan.id == saved.id)
        .or_else(|| imported.iter().position(|plan| plan.source_location.as_ref().map(|l| l.start.offset) == saved_offset))
        .or(if imported.len() == 1 { Some(0) } else { None });
    let found = position.map(|i| imported.swap_remove(i));
    classify(
        saved_plan_hash,
        &saved.provenance.imported_plan_hash,
        &saved.provenance.source_hash,
        current_source_hash,
        source_changed,
        plan_changed,
        found,
        focus_plan_hash,
    )
}

pub fn detect_continuous_focus_drift(saved: &ContinuousFocusPalettePlan, current: &Source) -> ContinuousFocusDriftResult {
    let current_source_hash = sha256_hex(current.bytes);
    let saved_plan_hash = focus_plan_hash(saved);
    let plan_changed = saved_plan_hash != saved.provenance.imported_plan_hash;
    let source_changed = current_source_hash != saved.provenance.source_hash;
    let mut imported = import_continuous_focus_palettes(current).continuous_focus_palettes;
    let saved_offset = saved.source_location.as_ref().map(|l| l.start.offset);
    let position = imported
        .iter()
        .position(|plan| plan.id == saved.id)
        .or_else(|| imported.iter().position(|plan| plan.source_location.as_ref().map(|l| l.start.offset) == saved_offset))
        .or(if imported.len() == 1 { Some(0) } else { None });
    let found = position.map(|i| imported.swap_remove(i));
    classify(
        saved_plan_hash,
        &saved.provenance.imported_plan_hash,
        &saved.provenance.source_hash,
        current_source_hash,
        source_changed,
        plan_changed,
        found,
        focus_plan_hash,
    )
}

pub fn assert_focus_plan_authority<P>(drift: &DriftResult<P>, authority: Option<&str>) -> Result<(), ServiceError> {
    if !drift.requires_authority || authority == Some("plan") {
        return Ok(());
    }
    if authority == Some("source") {
        return Err(ServiceError::new("FOCUS_SOURCE_AUTHORITATIVE", "The current source is authoritative; import it before planning source changes")
            .with_details(json!({
                "status": drift.status.as_str(),
                "currentSourceHash": drift.current_source_hash,
                "currentPlanHash": drift.current_plan_hash,
            })));
    }
    Err(ServiceError::new("FOCUS_DRIFT_AUTHORITY_REQUIRED", "Focus plan and source have drifted; select plan or source as authoritative before regeneration")
        .with_details(json!({
            "status": drift.status.as_str(),
            "savedSourceHash": drift.saved_source_hash,
            "currentSourceHash": drift.current_source_hash,
            "savedPlanHash": drift.saved_plan_hash,
            "currentPlanHash": drift.current_plan_hash,
        })))
}

/// True when the source changed in meaning after the plan was imported, so regenerating from the
/// plan would overwrite those changes.
pub fn has_semantic_source_drift<P>(drift: &DriftResult<P>) -> bool {
    if !drift.source_changed {
        return false;
    }
    if drift.status == FocusDriftStatus::TreeRemoved {
        return true;
    }
    drift.current_plan_hash != drift.imported_plan_hash && drift.current_plan_hash != drift.saved_plan_hash
}

pub fn assert_no_semantic_source_drift<P>(drift: &DriftResult<P>, source_path: &str) -> Result<(), ServiceError> {
    if !has_semantic_source_drift(drift) {
        return Ok(());
    }
    Err(ServiceError::new(
        "FOCUS_SOURCE_CHANGED_SINCE_PLAN",
        "The focus source changed in meaning after the plan was imported; rewriting from the plan would overwrite those changes. Import the current source with hoi4.focus_inspect, reapply the intended edit to the fresh plan, and retry",
    )
    .with_details(json!({
        "relativePath": source_path,
        "status": drift.status.as_str(),
        "savedSourceHash": drift.saved_source_hash,
        "currentSourceHash": drift.current_source_hash,
        "savedPlanHash": drift.saved_plan_hash,
        "currentPlanHash": drift.current_plan_hash,
        "importedPlanHash": drift.imported_plan_hash,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::with_source;

    const SOURCE: &str = "focus_tree = {\n\tid = t\n\tfocus = { id = a x = 0 y = 0 }\n}\n";

    fn imported(text: &str) -> FocusTreePlan {
        with_source(text.as_bytes(), "t.txt", |source| import_focus_trees(source, &FocusImportOptions::default()).plans.remove(0))
    }

    #[test]
    fn an_unchanged_source_is_clean_and_a_semantic_edit_needs_authority() {
        let plan = imported(SOURCE);
        let clean = with_source(SOURCE.as_bytes(), "t.txt", |s| detect_focus_drift(&plan, s, &FocusImportOptions::default()));
        assert_eq!(clean.status, FocusDriftStatus::Clean);
        assert!(!clean.requires_authority);
        let edited = SOURCE.replace("x = 0", "x = 3");
        let drift = with_source(edited.as_bytes(), "t.txt", |s| detect_focus_drift(&plan, s, &FocusImportOptions::default()));
        assert_eq!(drift.status, FocusDriftStatus::SourceChangedSemantically);
        assert!(drift.requires_authority);
        assert_eq!(assert_no_semantic_source_drift(&drift, "t.txt").unwrap_err().code, "FOCUS_SOURCE_CHANGED_SINCE_PLAN");
        assert_eq!(assert_focus_plan_authority(&drift, None).unwrap_err().code, "FOCUS_DRIFT_AUTHORITY_REQUIRED");
        assert_eq!(assert_focus_plan_authority(&drift, Some("source")).unwrap_err().code, "FOCUS_SOURCE_AUTHORITATIVE");
        assert!(assert_focus_plan_authority(&drift, Some("plan")).is_ok());
    }

    #[test]
    fn a_removed_tree_is_reported() {
        let plan = imported(SOURCE);
        let drift = with_source(b"other = {}\n", "t.txt", |s| detect_focus_drift(&plan, s, &FocusImportOptions::default()));
        assert_eq!(drift.status, FocusDriftStatus::TreeRemoved);
        assert!(drift.requires_authority);
    }
}
