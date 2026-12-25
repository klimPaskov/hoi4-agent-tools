//! The planning sidecar: planner metadata a focus source cannot hold, bound to the source hash.
//!
//! Ported from `src/hoi4_agent_tools/focus/planning.ts`.

use std::collections::HashMap;

use hoi4_core::canonical::{canonical_json, sha256_hex};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation};
use hoi4_engine::symbol_index::reader::{Assignment, Block, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

pub use crate::error::ServiceError;
use crate::importer::Source;
use crate::model::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusPlanningNodeMetadata {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_id: Option<String>,
    pub pinned: bool,
    pub visibility: FocusVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reveal: Option<FocusReveal>,
    pub convergence: bool,
    pub shared_support: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_label: Option<String>,
    pub ai_major_route: bool,
    pub ai_strategy_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_kind: Option<String>,
    /// Restores automatic placement intent after ordinary source coordinates are re-imported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_position: Option<FocusPosition>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusPlanningSidecar {
    pub schema_version: u32,
    pub tree_id: String,
    pub source_path: String,
    pub source_hash: String,
    pub branch_groups: Vec<FocusBranchGroup>,
    pub lane_groups: Vec<FocusLaneGroup>,
    pub entry_focus_ids: Vec<String>,
    pub continuous_focus_palette_ids: Vec<String>,
    pub continuous_focus_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_assignment: Option<FocusRuntimeAssignment>,
    pub focuses: Vec<FocusPlanningNodeMetadata>,
}

pub fn focus_planning_sidecar_path(relative_path: &str) -> String {
    let normalized = relative_path.replace('\\', "/");
    if normalized.to_lowercase().ends_with(".txt") {
        format!("{}.focus-plan.json", &normalized[..normalized.len() - 4])
    } else {
        format!("{normalized}.focus-plan.json")
    }
}

fn planning_node(focus: &FocusNodePlan) -> FocusPlanningNodeMetadata {
    FocusPlanningNodeMetadata {
        id: focus.id.clone(),
        label: focus.label.clone(),
        branch_id: focus.branch_id.clone(),
        lane_id: focus.lane_id.clone(),
        pinned: focus.position.pinned(),
        visibility: focus.visibility,
        reveal: focus.reveal.clone(),
        convergence: focus.convergence,
        shared_support: focus.shared_support,
        working_label: focus.localisation.working_label.clone(),
        ai_major_route: focus.ai.major_route,
        ai_strategy_ids: focus.ai.strategy_ids.clone(),
        payoff: focus.payoff.clone(),
        terminal_kind: focus.terminal_kind.clone(),
        auto_position: matches!(focus.position, FocusPosition::Auto { .. }).then(|| focus.position.clone()),
    }
}

pub fn create_focus_planning_sidecar(plan: &FocusTreePlan, source_hash: Option<&str>) -> FocusPlanningSidecar {
    FocusPlanningSidecar {
        schema_version: 1,
        tree_id: plan.id.clone(),
        source_path: plan.provenance.source_path.clone(),
        source_hash: source_hash.map_or_else(|| plan.provenance.source_hash.clone(), str::to_string),
        branch_groups: plan.branch_groups.clone(),
        lane_groups: plan.lane_groups.clone(),
        entry_focus_ids: plan.entry_focus_ids.clone(),
        continuous_focus_palette_ids: plan.continuous_focus_palette_ids.clone(),
        continuous_focus_ids: plan.continuous_focus_ids.clone(),
        runtime_assignment: plan.runtime_assignment.clone(),
        focuses: plan.focuses.iter().map(planning_node).collect(),
    }
}

pub fn serialize_focus_planning_sidecar(sidecar: &FocusPlanningSidecar) -> String {
    format!("{}\n", canonical_json(&serde_json::to_value(sidecar).expect("a sidecar serializes")))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn parse_focus_planning_sidecar(bytes: &[u8]) -> Result<FocusPlanningSidecar, ServiceError> {
    let text = String::from_utf8_lossy(bytes);
    let parsed: Json = serde_json::from_str(&text).map_err(|error| {
        ServiceError::new("FOCUS_PLANNING_SIDECAR_INVALID", "Planning sidecar is not valid JSON").with_details(json!({ "cause": error.to_string() }))
    })?;
    let invalid = |issue: String| {
        ServiceError::new("FOCUS_PLANNING_SIDECAR_INVALID", "Planning sidecar does not match focus-planning-sidecar.v1")
            .with_details(json!({ "issues": [{ "message": issue }] }))
    };
    let sidecar: FocusPlanningSidecar = serde_json::from_value(parsed).map_err(|error| invalid(error.to_string()))?;
    if sidecar.schema_version != 1 {
        return Err(invalid("schemaVersion must be 1".into()));
    }
    if sidecar.tree_id.is_empty()
        || sidecar.source_path.is_empty()
        || !is_sha256_hex(&sidecar.source_hash)
        || sidecar.focuses.iter().any(|focus| focus.id.is_empty())
    {
        return Err(invalid("treeId, sourcePath, sourceHash or a focus id is not valid".into()));
    }
    Ok(sidecar)
}

pub struct SidecarEnrichment {
    pub plan: FocusTreePlan,
    pub diagnostics: Vec<Diagnostic>,
    pub applied: bool,
}

fn reference_note(code: &str, severity: Severity, message: String, location: Option<&SourceLocation>) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, severity, Category::Reference, message);
    diagnostic.location = location.cloned();
    diagnostic
}

pub fn enrich_focus_plan_from_sidecar(plan: &FocusTreePlan, sidecar: &FocusPlanningSidecar) -> SidecarEnrichment {
    let location = plan.source_location.as_ref();
    if sidecar.tree_id != plan.id {
        return SidecarEnrichment {
            plan: plan.clone(),
            applied: false,
            diagnostics: vec![reference_note(
                "FOCUS_PLANNING_SIDECAR_TREE_MISMATCH",
                Severity::Error,
                format!("Planning sidecar targets {}, not {}", sidecar.tree_id, plan.id),
                location,
            )],
        };
    }
    if sidecar.source_path != plan.provenance.source_path {
        return SidecarEnrichment {
            plan: plan.clone(),
            applied: false,
            diagnostics: vec![reference_note(
                "FOCUS_PLANNING_SIDECAR_SOURCE_MISMATCH",
                Severity::Error,
                format!("Planning sidecar targets {}, not {}", sidecar.source_path, plan.provenance.source_path),
                location,
            )],
        };
    }
    if sidecar.source_hash != plan.provenance.source_hash {
        let mut diagnostic = reference_note(
            "FOCUS_PLANNING_SIDECAR_STALE",
            Severity::Warning,
            format!("Planning sidecar for {} does not match the active source hash", plan.id),
            location,
        );
        diagnostic.details = json!({ "sidecarSourceHash": sidecar.source_hash, "activeSourceHash": plan.provenance.source_hash }).as_object().cloned();
        return SidecarEnrichment { plan: plan.clone(), applied: false, diagnostics: vec![diagnostic] };
    }
    let mut enriched = plan.clone();
    enriched.branch_groups = sidecar.branch_groups.clone();
    enriched.lane_groups = sidecar.lane_groups.clone();
    enriched.entry_focus_ids = sidecar.entry_focus_ids.clone();
    enriched.continuous_focus_palette_ids = sidecar.continuous_focus_palette_ids.clone();
    enriched.continuous_focus_ids = sidecar.continuous_focus_ids.clone();
    enriched.runtime_assignment = sidecar.runtime_assignment.clone();
    let metadata: HashMap<&str, &FocusPlanningNodeMetadata> = sidecar.focuses.iter().map(|focus| (focus.id.as_str(), focus)).collect();
    for focus in &mut enriched.focuses {
        let Some(saved) = metadata.get(focus.id.as_str()) else { continue };
        focus.label = saved.label.clone();
        focus.branch_id = saved.branch_id.clone();
        focus.lane_id = saved.lane_id.clone();
        if let Some(auto) = &saved.auto_position {
            focus.position = auto.clone();
        } else {
            match &mut focus.position {
                FocusPosition::Fixed { pinned, .. } | FocusPosition::Relative { pinned, .. } => *pinned = saved.pinned,
                FocusPosition::Auto { .. } => {}
            }
        }
        focus.visibility = saved.visibility;
        focus.reveal = saved.reveal.clone();
        focus.convergence = saved.convergence;
        focus.shared_support = saved.shared_support;
        focus.localisation.working_label = saved.working_label.clone();
        focus.ai.major_route = saved.ai_major_route;
        focus.ai.strategy_ids = saved.ai_strategy_ids.clone();
        focus.payoff = saved.payoff.clone();
        focus.terminal_kind = saved.terminal_kind.clone();
    }
    enriched.provenance.imported_plan_hash = focus_plan_hash(&enriched);
    SidecarEnrichment {
        plan: enriched,
        applied: true,
        diagnostics: vec![reference_note(
            "FOCUS_PLANNING_SIDECAR_APPLIED",
            Severity::Info,
            format!("Applied source-hash-bound planning metadata for {}", plan.id),
            location,
        )],
    }
}

fn source_map_for(
    source: &Source,
    plan_id: &str,
    container_key: &str,
    plan_locations: &HashMap<&str, Option<&SourceLocation>>,
    generated_path: Option<&str>,
) -> FocusGeneratedSourceMap {
    let container = source.document.root.assignments().find(|a: &&Assignment| {
        a.key.value == container_key && matches!(&a.value, Value::Block(block) if block.first_scalar("id").is_some_and(|id| id.value == plan_id))
    });
    let mut mappings = Vec::new();
    if let Some(Assignment { value: Value::Block(container_block), .. }) = container {
        mappings = focus_assignments(container_block)
            .filter_map(|assignment| {
                let Value::Block(block) = &assignment.value else { return None };
                let focus_id = block.first_scalar("id")?.value.to_string();
                let generated = source_location_of(source, assignment, &focus_id);
                let plan_node = plan_locations.get(focus_id.as_str()).and_then(|location| (*location).cloned());
                Some(FocusGeneratedSourceMapping { focus_id, generated_location: generated, plan_node_location: plan_node })
            })
            .collect();
    }
    FocusGeneratedSourceMap {
        schema_version: 1,
        tree_id: plan_id.to_string(),
        generated_path: generated_path.unwrap_or(source.path).to_string(),
        generated_sha256: sha256_hex(source.bytes),
        mappings,
    }
}

fn focus_assignments<'b, 'a>(block: &'b Block<'a>) -> impl Iterator<Item = &'b Assignment<'a>> {
    block.assignments().filter(|a| a.key.value == "focus")
}

fn source_location_of(source: &Source, assignment: &Assignment, symbol: &str) -> SourceLocation {
    source.location(assignment.key.start, assignment.end(), Some(symbol))
}

pub fn focus_source_map_for_document(source: &Source, plan: &FocusTreePlan, generated_path: Option<&str>) -> FocusGeneratedSourceMap {
    let locations: HashMap<&str, Option<&SourceLocation>> = plan.focuses.iter().map(|focus| (focus.id.as_str(), focus.source_location.as_ref())).collect();
    source_map_for(source, &plan.id, "focus_tree", &locations, generated_path)
}

pub fn continuous_focus_source_map_for_document(source: &Source, plan: &ContinuousFocusPalettePlan, generated_path: Option<&str>) -> FocusGeneratedSourceMap {
    let locations: HashMap<&str, Option<&SourceLocation>> = plan.focuses.iter().map(|focus| (focus.id.as_str(), focus.source_location.as_ref())).collect();
    source_map_for(source, &plan.id, "continuous_focus_palette", &locations, generated_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::{FocusImportOptions, import_focus_trees, with_source};

    const SOURCE: &str = "focus_tree = {\n\tid = t\n\tfocus = { id = a x = 0 y = 0 }\n\tfocus = { id = b prerequisite = { focus = a } }\n}\n";

    fn plan() -> FocusTreePlan {
        with_source(SOURCE.as_bytes(), "common/national_focus/t.txt", |source| import_focus_trees(source, &FocusImportOptions::default()).plans.remove(0))
    }

    #[test]
    fn the_sidecar_path_replaces_the_extension() {
        assert_eq!(focus_planning_sidecar_path("common\\national_focus\\t.txt"), "common/national_focus/t.focus-plan.json");
        assert_eq!(focus_planning_sidecar_path("a/b"), "a/b.focus-plan.json");
    }

    #[test]
    fn a_sidecar_round_trips_and_applies_only_to_its_own_source() {
        let mut plan = plan();
        plan.focuses[1].label = "Second".into();
        plan.focuses[1].branch_id = Some("br".into());
        let sidecar = create_focus_planning_sidecar(&plan, None);
        let text = serialize_focus_planning_sidecar(&sidecar);
        let parsed = parse_focus_planning_sidecar(text.as_bytes()).unwrap();
        assert_eq!(parsed, sidecar);
        let fresh = self::plan();
        let applied = enrich_focus_plan_from_sidecar(&fresh, &parsed);
        assert!(applied.applied);
        assert_eq!(applied.plan.focuses[1].label, "Second");
        assert_eq!(applied.plan.focuses[1].branch_id.as_deref(), Some("br"));
        assert_eq!(applied.diagnostics[0].code, "FOCUS_PLANNING_SIDECAR_APPLIED");
        let mut stale = parsed.clone();
        stale.source_hash = "0".repeat(64);
        let refused = enrich_focus_plan_from_sidecar(&fresh, &stale);
        assert!(!refused.applied);
        assert_eq!(refused.diagnostics[0].code, "FOCUS_PLANNING_SIDECAR_STALE");
        let mut other = parsed;
        other.tree_id = "x".into();
        assert_eq!(enrich_focus_plan_from_sidecar(&fresh, &other).diagnostics[0].code, "FOCUS_PLANNING_SIDECAR_TREE_MISMATCH");
    }

    #[test]
    fn a_malformed_sidecar_is_refused_with_the_typescript_code() {
        assert_eq!(parse_focus_planning_sidecar(b"{").unwrap_err().code, "FOCUS_PLANNING_SIDECAR_INVALID");
        assert_eq!(parse_focus_planning_sidecar(b"{\"schemaVersion\":1}").unwrap_err().code, "FOCUS_PLANNING_SIDECAR_INVALID");
    }

    #[test]
    fn the_source_map_lists_each_focus_with_its_generated_location() {
        let plan = plan();
        let map = with_source(SOURCE.as_bytes(), "common/national_focus/t.txt", |source| focus_source_map_for_document(source, &plan, None));
        assert_eq!(map.mappings.iter().map(|m| m.focus_id.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(map.mappings[0].generated_location.start.line, 3);
        assert_eq!(map.generated_sha256, sha256_hex(SOURCE.as_bytes()));
    }
}
