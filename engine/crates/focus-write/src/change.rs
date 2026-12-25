//! What a focus rewrite would write: the new source and planning sidecar, the drift against the
//! saved plan, the source map and the validation of the proposal. Nothing is written here.
//!
//! Ported from the steps of `FocusWorkbench.planChanges` and `planContinuousChanges` of
//! `src/hoi4_agent_tools/focus/service.ts` that come before the artifacts and the transaction.

use hoi4_core::canonical::{hash_canonical, sha256_hex};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use hoi4_engine::symbol_index::records::Positions;
use hoi4_script_write::source::{Decoded, Source as Document};
use serde_json::{Value, json};

use crate::drift::{FocusDriftStatus, assert_focus_plan_authority, assert_no_semantic_source_drift, detect_continuous_focus_drift, detect_focus_drift};
use crate::error::ServiceError;
use crate::importer::{FocusImportOptions, ReferenceCatalog, Source, import_continuous_focus_palettes, import_focus_trees};
use crate::layout::layout_focus_tree;
use crate::lint::{FocusLintIndex, FocusLintOptions, lint_continuous_focus_palette, lint_focus_tree};
use crate::model::*;
use crate::planning::{
    continuous_focus_source_map_for_document, create_focus_planning_sidecar, enrich_focus_plan_from_sidecar, focus_planning_sidecar_path,
    focus_source_map_for_document, parse_focus_planning_sidecar, serialize_focus_planning_sidecar,
};
use crate::source_update::{update_continuous_focus_palette_source, update_focus_tree_source};

/// The caller's choices for one proposal.
#[derive(Clone, Copy, Debug)]
pub struct ChangeRequest<'a> {
    pub relative_path: &'a str,
    pub create_if_missing: bool,
    /// `plan` or `source`; `plan` when the caller names none.
    pub authority: Option<&'a str>,
    /// Refuse when the source changed in meaning after the plan was imported.
    pub refuse_semantic_drift: bool,
}

/// What the validation of a tree proposal reads beside the proposal.
#[derive(Clone, Copy, Default)]
pub struct ChangeContext<'a> {
    pub references: Option<&'a ReferenceCatalog>,
    pub index: Option<&'a dyn FocusLintIndex>,
}

pub struct Validation {
    pub diagnostics: Vec<Diagnostic>,
    pub checks: Vec<Value>,
}

pub struct ProposedChange {
    /// The bytes of the source after the change.
    pub after: Vec<u8>,
    /// The sidecar path and content; a continuous palette has none.
    pub sidecar: Option<(String, Vec<u8>)>,
    pub operation_id: String,
    pub drift_status: FocusDriftStatus,
    pub source_changed: bool,
    pub plan_changed: bool,
    pub source_created: bool,
    pub target_created: bool,
    pub source_map: FocusGeneratedSourceMap,
    pub validation: Validation,
}

/// `underSourceRoots`: strictly beneath one of the roots.
fn under_source_roots(relative_path: &str, roots: &[String]) -> bool {
    let normalized = |value: &str| {
        let forward = value.replace('\\', "/");
        forward.strip_prefix("./").unwrap_or(&forward).trim_end_matches('/').to_lowercase()
    };
    let candidate = normalized(relative_path);
    roots.iter().any(|root| candidate.strip_prefix(&normalized(root)).is_some_and(|rest| rest.starts_with('/')))
}

/// Runs `body` on a parsed document as the importer reads it, without parsing it again.
fn as_source<T>(document: &Document<'_>, bytes: &[u8], body: impl FnOnce(&Source) -> T) -> T {
    let text = document.text();
    let positions = Positions::new(text);
    body(&Source { path: &document.path, bytes, text, document: &document.document, positions: &positions })
}

fn hard(diagnostic: &Diagnostic) -> bool {
    diagnostic.severity.blocks()
}

fn check(id: &str, passed: bool, message: &str) -> Value {
    json!({ "id": id, "passed": passed, "message": message })
}

fn operation_id(prefix: &str, value: &Value) -> String {
    let hash = hash_canonical(value);
    format!("{prefix}_{}", hash.get(..24).unwrap_or(&hash))
}

fn blocker(code: &str, message: String, operation_id: &str) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, Severity::Blocker, Category::Validation, message);
    diagnostic.operation_id = Some(operation_id.to_string());
    diagnostic
}

fn incomplete_map(mapped: usize, expected: usize, noun: &str) -> ServiceError {
    ServiceError::new("FOCUS_SOURCE_MAP_INCOMPLETE", format!("Generated source map covers {mapped} of {expected} {noun}"))
}

/// `validateProposedFocus`: the proposal read back as the game would read it.
fn validate_tree(
    plan: &FocusTreePlan,
    context: &ChangeContext,
    after: &[u8],
    sidecar: &[u8],
    display_path: &str,
    mapped: usize,
    operation_id: &str,
) -> Result<Validation, ServiceError> {
    let decoded = Decoded::new(after);
    let document = Document::new(&decoded, display_path);
    let options = FocusImportOptions { references: context.references, native_effects: None };
    let imported = as_source(&document, after, |source| import_focus_trees(source, &options));
    let mut diagnostics = imported.diagnostics;
    let mut proposed = imported.plans.into_iter().find(|candidate| candidate.id == plan.id);
    if let Some(found) = proposed.take() {
        let enriched = enrich_focus_plan_from_sidecar(&found, &parse_focus_planning_sidecar(sidecar)?);
        diagnostics.extend(enriched.diagnostics);
        proposed = Some(enriched.plan);
    }
    match &proposed {
        Some(found) => {
            let layout = layout_focus_tree(found, &FocusLayoutOptions::default())?;
            let lint = FocusLintOptions { index: context.index, layout: Some(&layout), references: context.references, ..Default::default() };
            diagnostics.extend(lint_focus_tree(found, &lint)?);
        }
        None => diagnostics.push(blocker("FOCUS_PROPOSED_TREE_MISSING", format!("Compiled source does not contain focus tree {}", plan.id), operation_id)),
    }
    let syntax_passed = !document.has_blocking();
    let lint_passed = !diagnostics.iter().any(hard);
    Ok(Validation {
        diagnostics,
        checks: vec![
            check("focus-source-syntax", syntax_passed, "Compiled focus source parses safely"),
            check("focus-tree-present", proposed.is_some(), "Compiled source contains the requested focus tree"),
            check("focus-lint", lint_passed, "Compiled focus tree has no blocking lint findings"),
            check("focus-source-map-complete", mapped == plan.focuses.len(), "Every proposed focus block maps to its planning node"),
            check("focus-planning-sidecar-present", true, "Non-Clausewitz planning metadata is persisted beside the source"),
        ],
    })
}

/// The proposal for one national focus tree. `before` is the mod's source, `None` when the file
/// does not exist and the request creates it.
pub fn propose_focus_change(
    before: Option<&[u8]>,
    plan: &FocusTreePlan,
    layout: Option<&FocusLayoutResult>,
    request: &ChangeRequest,
    focus_roots: &[String],
    context: &ChangeContext,
) -> Result<ProposedChange, ServiceError> {
    if !request.relative_path.to_lowercase().ends_with(".txt") || !under_source_roots(request.relative_path, focus_roots) {
        return Err(ServiceError::new("FOCUS_SOURCE_PATH_INVALID", "National focus source must be a .txt file beneath a configured focus root")
            .with_details(json!({ "relativePath": request.relative_path })));
    }
    let source_created = before.is_none();
    let bytes = before.unwrap_or_default();
    let display_path = format!("mod:{}", request.relative_path);
    let decoded = Decoded::new(bytes);
    let document = Document::new(&decoded, &display_path);
    let options = FocusImportOptions { references: context.references, native_effects: None };
    let (exact_exists, drift) = as_source(&document, bytes, |source| {
        let exists = import_focus_trees(source, &options).plans.iter().any(|candidate| candidate.id == plan.id);
        (exists, detect_focus_drift(plan, source, &options))
    });
    if request.create_if_missing && !source_created && !exact_exists {
        return Err(ServiceError::new(
            "FOCUS_CREATE_REQUIRES_NEW_SOURCE",
            "Creating a national focus tree requires a new mod source file so an existing source and its planning sidecar cannot be repurposed",
        )
        .with_details(json!({ "relativePath": request.relative_path, "treeId": plan.id })));
    }
    let target_created = source_created && !exact_exists;
    if !target_created {
        if request.refuse_semantic_drift {
            assert_no_semantic_source_drift(&drift, request.relative_path)?;
        }
        assert_focus_plan_authority(&drift, Some(request.authority.unwrap_or("plan")))?;
    }
    let computed;
    let layout = match layout {
        Some(layout) => layout,
        None => {
            computed = layout_focus_tree(plan, &FocusLayoutOptions::default())?;
            &computed
        }
    };
    let current = if target_created { None } else { drift.current_source_plan.as_ref() };
    let after = update_focus_tree_source(&document, current, plan, layout)?.unwrap_or_else(|| bytes.to_vec());
    let after_hash = sha256_hex(&after);
    let sidecar_path = focus_planning_sidecar_path(request.relative_path);
    let mut sidecar_plan = plan.clone();
    sidecar_plan.provenance.source_path = display_path.clone();
    sidecar_plan.provenance.source_hash = after_hash.clone();
    let sidecar = serialize_focus_planning_sidecar(&create_focus_planning_sidecar(&sidecar_plan, Some(&after_hash))).into_bytes();
    let operation = operation_id(
        "focus_change",
        &json!({
            "treeId": plan.id,
            "relativePath": request.relative_path,
            "layoutHash": layout.layout_hash,
            "afterHash": after_hash,
            "sidecarHash": sha256_hex(&sidecar),
        }),
    );
    let proposed = Decoded::new(&after);
    let proposed_document = Document::new(&proposed, &display_path);
    let source_map = as_source(&proposed_document, &after, |source| focus_source_map_for_document(source, &sidecar_plan, None));
    if source_map.mappings.len() != plan.focuses.len() {
        return Err(incomplete_map(source_map.mappings.len(), plan.focuses.len(), "focuses"));
    }
    let validation = validate_tree(plan, context, &after, &sidecar, &display_path, source_map.mappings.len(), &operation)?;
    Ok(ProposedChange {
        after,
        sidecar: Some((sidecar_path, sidecar)),
        operation_id: operation,
        drift_status: if target_created { FocusDriftStatus::TargetMissing } else { drift.status },
        source_changed: drift.source_changed,
        plan_changed: drift.plan_changed,
        source_created,
        target_created,
        source_map,
        validation,
    })
}

fn validate_palette(plan: &ContinuousFocusPalettePlan, after: &[u8], display_path: &str, mapped: usize, operation_id: &str) -> Validation {
    let decoded = Decoded::new(after);
    let document = Document::new(&decoded, display_path);
    let imported = as_source(&document, after, import_continuous_focus_palettes);
    let proposed = imported.continuous_focus_palettes.iter().find(|candidate| candidate.id == plan.id);
    let mut diagnostics = imported.diagnostics;
    if let Some(found) = proposed {
        diagnostics.extend(lint_continuous_focus_palette(found));
    }
    for diagnostic in &mut diagnostics {
        if hard(diagnostic) && diagnostic.operation_id.is_none() {
            diagnostic.operation_id = Some(operation_id.to_string());
        }
    }
    if proposed.is_none() {
        diagnostics.push(blocker(
            "CONTINUOUS_FOCUS_PROPOSED_PALETTE_MISSING",
            format!("Compiled source does not contain continuous focus palette {}", plan.id),
            operation_id,
        ));
    }
    let passed = proposed.is_some() && !diagnostics.iter().any(hard);
    let checks = vec![
        check("continuous-focus-syntax", !document.has_blocking(), "Compiled continuous focus source parses safely"),
        check("continuous-focus-palette-present", proposed.is_some(), "Compiled source contains the requested palette"),
        check("continuous-focus-lint", passed, "Compiled continuous focus palette has no blocking lint findings"),
        check("continuous-focus-source-map-complete", mapped == plan.focuses.len(), "Every proposed continuous focus block maps to its planning node"),
    ];
    Validation { diagnostics, checks }
}

/// The proposal for one continuous focus palette.
pub fn propose_continuous_change(before: Option<&[u8]>, plan: &ContinuousFocusPalettePlan, request: &ChangeRequest) -> Result<ProposedChange, ServiceError> {
    let roots = ["common/continuous_focus".to_string()];
    if !request.relative_path.to_lowercase().ends_with(".txt") || !under_source_roots(request.relative_path, &roots) {
        return Err(ServiceError::new("CONTINUOUS_FOCUS_SOURCE_PATH_INVALID", "Continuous focus source must be a .txt file beneath common/continuous_focus")
            .with_details(json!({ "relativePath": request.relative_path })));
    }
    let source_created = before.is_none();
    let bytes = before.unwrap_or_default();
    let display_path = format!("mod:{}", request.relative_path);
    let decoded = Decoded::new(bytes);
    let document = Document::new(&decoded, &display_path);
    let (exact_exists, drift) = as_source(&document, bytes, |source| {
        let exists = import_continuous_focus_palettes(source).continuous_focus_palettes.iter().any(|candidate| candidate.id == plan.id);
        (exists, detect_continuous_focus_drift(plan, source))
    });
    if request.create_if_missing && !source_created && !exact_exists {
        return Err(ServiceError::new(
            "CONTINUOUS_FOCUS_CREATE_REQUIRES_NEW_SOURCE",
            "Creating a continuous-focus palette requires a new mod source file so unrelated existing source is never repurposed",
        )
        .with_details(json!({ "relativePath": request.relative_path, "paletteId": plan.id })));
    }
    let target_created = source_created && !exact_exists;
    if !target_created {
        if request.refuse_semantic_drift {
            assert_no_semantic_source_drift(&drift, request.relative_path)?;
        }
        assert_focus_plan_authority(&drift, Some(request.authority.unwrap_or("plan")))?;
    }
    let current = if target_created { None } else { drift.current_source_plan.as_ref() };
    let after = update_continuous_focus_palette_source(&document, current, plan)?.unwrap_or_else(|| bytes.to_vec());
    let after_hash = sha256_hex(&after);
    let operation = operation_id("continuous_focus_change", &json!({ "paletteId": plan.id, "relativePath": request.relative_path, "afterHash": after_hash }));
    let proposed = Decoded::new(&after);
    let proposed_document = Document::new(&proposed, &display_path);
    let source_map = as_source(&proposed_document, &after, |source| continuous_focus_source_map_for_document(source, plan, None));
    if source_map.mappings.len() != plan.focuses.len() {
        return Err(incomplete_map(source_map.mappings.len(), plan.focuses.len(), "continuous focuses"));
    }
    let validation = validate_palette(plan, &after, &display_path, source_map.mappings.len(), &operation);
    Ok(ProposedChange {
        after,
        sidecar: None,
        operation_id: operation,
        drift_status: if target_created { FocusDriftStatus::TargetMissing } else { drift.status },
        source_changed: drift.source_changed,
        plan_changed: drift.plan_changed,
        source_created,
        target_created,
        source_map,
        validation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_outside_the_focus_roots_is_refused_and_the_root_itself_too() {
        let roots = vec!["common/national_focus".to_string()];
        assert!(under_source_roots("common\\national_focus\\a.txt", &roots));
        assert!(!under_source_roots("common/national_focus", &roots));
        assert!(!under_source_roots("events/a.txt", &roots));
    }
}
