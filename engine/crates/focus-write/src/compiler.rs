//! Compiles focus tree and continuous palette plans back to Clausewitz source.
//!
//! Ported from `src/hoi4_agent_tools/focus/compiler.ts`.

use std::collections::HashMap;

use serde_json::json;

use crate::error::ServiceError;
use crate::importer::with_source;
use crate::model::*;
use crate::planning::{continuous_focus_source_map_for_document, focus_source_map_for_document};
use crate::quality::js::number_text;

/// A compiled source text with the map from focus ids to generated locations.
#[derive(Clone, Debug, PartialEq)]
pub struct FocusCompiledSource {
    pub source: String,
    pub source_map: FocusGeneratedSourceMap,
}

/// JavaScript's `\s` and `trim()` set.
pub fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `FOCUS_COST_CONSTANT_PATTERN`: `^@[A-Za-z_][A-Za-z0-9_]*$`.
pub fn is_focus_cost_constant(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('@') else { return false };
    let mut characters = rest.chars();
    match characters.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => characters.all(|c| c.is_ascii_alphanumeric() || c == '_'),
        _ => false,
    }
}

pub fn focus_cost_text(cost: &FocusCost) -> Result<String, ServiceError> {
    match cost {
        FocusCost::Number(value) if value.is_finite() => return Ok(number_text(*value)),
        FocusCost::Constant(text) if text.encode_utf16().count() <= 256 && is_focus_cost_constant(text) => return Ok(text.clone()),
        _ => {}
    }
    let shown = match cost {
        FocusCost::Number(value) => json!(if value.is_nan() {
            "NaN".to_string()
        } else if *value < 0.0 {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        }),
        FocusCost::Constant(text) => json!(text),
    };
    Err(ServiceError::new("FOCUS_COST_INVALID", "Focus cost must be a finite number or a safe @constant token").with_details(json!({ "cost": shown })))
}

fn indent(level: usize) -> String {
    "\t".repeat(level)
}

fn normalize_multiline(text: &str) -> Vec<String> {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = js_trim(&unified).split('\n').collect();
    let leading = |line: &str| line.chars().take_while(|c| *c == '\t' || *c == ' ').count();
    let non_blank: Vec<usize> = lines.iter().skip(1).filter(|line| !js_trim(line).is_empty()).map(|line| leading(line)).collect();
    let common = non_blank.iter().copied().min().unwrap_or(0);
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| if index == 0 { line.trim_start_matches(is_js_space).to_string() } else { line.chars().skip(common).collect() })
        .collect()
}

fn indented_raw(text: &str, level: usize) -> String {
    normalize_multiline(text).iter().map(|line| format!("{}{line}", indent(level))).collect::<Vec<_>>().join("\n")
}

fn block_assignment(key: &str, text: &str, level: usize) -> String {
    let lines = normalize_multiline(text);
    if lines.len() == 1 {
        return format!("{}{key} = {}", indent(level), lines[0]);
    }
    let mut out = vec![format!("{}{key} = {}", indent(level), lines[0])];
    out.extend(lines.iter().skip(1).map(|line| format!("{}{line}", indent(level))));
    out.join("\n")
}

fn block_body(text: &str) -> String {
    let trimmed = js_trim(text);
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return trimmed.to_string();
    }
    js_trim(&trimmed[1..trimmed.len() - 1]).to_string()
}

fn route_lock_body(lock: &FocusRouteLock) -> String {
    let mut predicates: Vec<String> = lock.required_focus_ids.iter().map(|id| format!("has_completed_focus = {id}")).collect();
    predicates.extend(lock.excluded_focus_ids.iter().map(|id| format!("NOT = {{ has_completed_focus = {id} }}")));
    if lock.always_impossible == Some(true) {
        predicates.push("always = no".into());
    }
    if predicates.is_empty() {
        return "always = yes".into();
    }
    if lock.mode == "any" && predicates.len() > 1 { format!("OR = {{ {} }}", predicates.join(" ")) } else { predicates.join(" ") }
}

/// `available` or `allow_branch` trigger text of a focus, with its route locks appended.
pub fn focus_trigger_block_text(focus: &FocusNodePlan, field: &str) -> Option<String> {
    let raw = if field == "available" {
        focus.availability.as_ref()
    } else {
        focus.allow_branch.as_ref().or_else(|| focus.reveal.as_ref().and_then(|r| r.trigger.as_ref()))
    };
    let locks = focus.route_locks.iter().filter(|lock| lock.field.as_deref().unwrap_or("available") == field);
    let mut parts: Vec<String> = Vec::new();
    if let Some(raw) = raw {
        let body = block_body(&raw.text);
        if !body.is_empty() {
            parts.push(body);
        }
    }
    parts.extend(locks.map(route_lock_body));
    if parts.is_empty() { None } else { Some(format!("{{ {} }}", parts.join(" "))) }
}

fn icon_lines(icons: &[FocusIcon], level: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for icon in icons {
        match icon {
            FocusIcon::Static { sprite, .. } => lines.push(format!("{}icon = {sprite}", indent(level))),
            FocusIcon::Dynamic { sprite, trigger, .. } => {
                lines.push(format!("{}icon = {{", indent(level)));
                if let Some(trigger) = trigger {
                    lines.push(block_assignment("trigger", &trigger.text, level + 1));
                }
                lines.push(format!("{}value = {sprite}", indent(level + 1)));
                lines.push(format!("{}}}", indent(level)));
            }
        }
    }
    lines
}

fn position_lines(focus: &FocusNodePlan, layout: Option<&FocusLayoutResult>) -> Result<Vec<String>, ServiceError> {
    match &focus.position {
        FocusPosition::Relative { x, y, relative_to, .. } => Ok(vec![format!("x = {x}"), format!("y = {y}"), format!("relative_position_id = {relative_to}")]),
        FocusPosition::Fixed { x, y, .. } => Ok(vec![format!("x = {x}"), format!("y = {y}")]),
        FocusPosition::Auto { .. } => {
            let placed = layout.and_then(|l| l.nodes.iter().find(|n| n.id == focus.id));
            match placed {
                None => Err(ServiceError::new("FOCUS_LAYOUT_REQUIRED", format!("Automatic focus {} has no layout position", focus.id))
                    .with_details(json!({ "focusId": focus.id }))),
                Some(node) => Ok(vec![format!("x = {}", node.x), format!("y = {}", node.y)]),
            }
        }
    }
}

/// `/^\s*(?:hidden|crisis|continuous)\s*=/iu`.
fn starts_with_planner_only_field(text: &str) -> bool {
    let fold = |c: char| if c == '\u{17f}' { 's' } else { c.to_ascii_lowercase() };
    let rest: Vec<char> = text.trim_start_matches(is_js_space).chars().map(fold).collect();
    ["hidden", "crisis", "continuous"].iter().any(|word| {
        let word: Vec<char> = word.chars().collect();
        rest.len() >= word.len() && rest[..word.len()] == word[..] && {
            let after = rest[word.len()..].iter().copied().skip_while(|c| is_js_space(*c)).next();
            after == Some('=')
        }
    })
}

fn sorted_raw(raw: &[RawPassthroughEntry]) -> Vec<&RawPassthroughEntry> {
    let mut sorted: Vec<&RawPassthroughEntry> = raw.iter().collect();
    sorted.sort_by_key(|entry| entry.order);
    sorted
}

pub fn compile_focus_block(focus: &FocusNodePlan, layout: Option<&FocusLayoutResult>) -> Result<String, ServiceError> {
    let invalid = focus.raw_passthrough.iter().find(|entry| {
        entry.key.as_ref().is_some_and(|key| ["hidden", "crisis", "continuous"].contains(&key.to_lowercase().as_str()))
            || starts_with_planner_only_field(&entry.text)
    });
    if let Some(entry) = invalid {
        return Err(ServiceError::new(
            "FOCUS_INVALID_NATIONAL_FIELD",
            format!("Focus {} contains planner-only or continuous metadata in national-focus source passthrough", focus.id),
        )
        .with_details(json!({ "focusId": focus.id, "field": entry.key })));
    }
    let mut lines: Vec<String> = vec![format!("{}focus = {{", indent(1)), format!("{}id = {}", indent(2), focus.id)];
    lines.extend(icon_lines(&focus.icons, 2));
    for group in &focus.prerequisites.groups {
        let targets = group.focus_ids.iter().map(|id| format!("focus = {id}")).collect::<Vec<_>>().join(" ");
        let raw = group.raw_passthrough.iter().map(|entry| js_trim(&entry.text).to_string()).collect::<Vec<_>>().join(" ");
        let joined = [targets, raw].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
        lines.push(format!("{}prerequisite = {{ {joined} }}", indent(2)));
    }
    if !focus.mutually_exclusive.is_empty() {
        lines.push(format!(
            "{}mutually_exclusive = {{ {} }}",
            indent(2),
            focus.mutually_exclusive.iter().map(|id| format!("focus = {id}")).collect::<Vec<_>>().join(" ")
        ));
    }
    lines.extend(position_lines(focus, layout)?.into_iter().map(|line| format!("{}{line}", indent(2))));
    if let Some(cost) = &focus.cost {
        lines.push(format!("{}cost = {}", indent(2), focus_cost_text(cost)?));
    }
    if let Some(availability) = focus_trigger_block_text(focus, "available") {
        lines.push(block_assignment("available", &availability, 2));
    }
    if let Some(bypass) = &focus.bypass {
        lines.push(block_assignment("bypass", &bypass.text, 2));
    }
    let allow_branch = focus_trigger_block_text(focus, "allow_branch");
    if focus.visibility != FocusVisibility::Normal && allow_branch.is_none() {
        let visibility = match focus.visibility {
            FocusVisibility::Hidden => "hidden",
            FocusVisibility::Crisis => "crisis",
            FocusVisibility::Conditional => "conditional",
            FocusVisibility::Normal => "normal",
        };
        return Err(ServiceError::new(
            "FOCUS_VISIBILITY_TRIGGER_REQUIRED",
            format!("{visibility} focus {} requires an engine-valid allow_branch trigger", focus.id),
        )
        .with_details(json!({ "focusId": focus.id, "visibility": visibility })));
    }
    if let Some(allow_branch) = allow_branch {
        lines.push(block_assignment("allow_branch", &allow_branch, 2));
    }
    if !focus.filters.is_empty() {
        lines.push(format!("{}search_filters = {{ {} }}", indent(2), focus.filters.join(" ")));
    }
    if let Some(raw) = &focus.ai.raw {
        lines.push(block_assignment("ai_will_do", &raw.text, 2));
    }
    if let Some(reward) = &focus.completion_reward {
        lines.push(block_assignment("completion_reward", &reward.text, 2));
    }
    for raw in sorted_raw(&focus.raw_passthrough) {
        lines.push(indented_raw(&raw.text, 2));
    }
    lines.push(format!("{}}}", indent(1)));
    Ok(lines.join("\n"))
}

pub fn compile_continuous_focus_block(focus: &ContinuousFocusDefinition) -> String {
    let mut lines = vec![format!("{}focus = {{", indent(1)), format!("{}id = {}", indent(2), focus.id)];
    lines.extend(icon_lines(&focus.icons, 2));
    for raw in sorted_raw(&focus.raw_passthrough) {
        lines.push(indented_raw(&raw.text, 2));
    }
    lines.push(format!("{}}}", indent(1)));
    lines.join("\n")
}

pub fn compile_continuous_focus_palette(plan: &ContinuousFocusPalettePlan) -> String {
    let mut lines = vec!["continuous_focus_palette = {".to_string(), format!("{}id = {}", indent(1), plan.id)];
    if let Some(assignment) = &plan.country_assignment {
        lines.push(block_assignment("country", &assignment.raw.text, 1));
    }
    if plan.default {
        lines.push(format!("{}default = yes", indent(1)));
    }
    if let Some(reset) = plan.reset_on_civil_war {
        lines.push(format!("{}reset_on_civilwar = {}", indent(1), if reset { "yes" } else { "no" }));
    }
    if let Some(position) = plan.position {
        lines.push(format!("{}position = {{ x = {} y = {} }}", indent(1), position.x, position.y));
    }
    for focus in &plan.focuses {
        lines.push(String::new());
        lines.push(compile_continuous_focus_block(focus));
    }
    for raw in sorted_raw(&plan.raw_passthrough) {
        lines.push(String::new());
        lines.push(indented_raw(&raw.text, 1));
    }
    lines.push("}".into());
    lines.join("\n")
}

pub fn compile_focus_tree(plan: &FocusTreePlan, layout: Option<&FocusLayoutResult>) -> Result<String, ServiceError> {
    if let Some(layout) = layout {
        if layout.tree_id != plan.id {
            return Err(ServiceError::new("FOCUS_LAYOUT_TREE_MISMATCH", "Layout belongs to a different focus tree")
                .with_details(json!({ "planTreeId": plan.id, "layoutTreeId": layout.tree_id })));
        }
    }
    let mut lines: Vec<String> = vec!["focus_tree = {".to_string(), format!("{}id = {}", indent(1), plan.id)];
    if let Some(assignment) = &plan.country_assignment {
        lines.push(block_assignment("country", &assignment.raw.text, 1));
    }
    if plan.default {
        lines.push(format!("{}default = yes", indent(1)));
    }
    for shared in &plan.shared_focus_ids {
        lines.push(format!("{}shared_focus = {shared}", indent(1)));
    }
    if let Some(position) = plan.continuous_focus_position {
        lines.push(format!("{}continuous_focus_position = {{ x = {} y = {} }}", indent(1), position.x, position.y));
    }
    if let Some(initial) = &plan.initial_show_position {
        lines.push(block_assignment("initial_show_position", &initial.text, 1));
    }
    for focus in &plan.focuses {
        lines.push(String::new());
        lines.push(compile_focus_block(focus, layout)?);
    }
    for raw in sorted_raw(&plan.raw_passthrough) {
        lines.push(String::new());
        lines.push(indented_raw(&raw.text, 1));
    }
    lines.push("}".into());
    Ok(lines.join("\n"))
}

pub fn compile_focus_tree_with_source_map(
    plan: &FocusTreePlan,
    layout: Option<&FocusLayoutResult>,
    generated_path: Option<&str>,
) -> Result<FocusCompiledSource, ServiceError> {
    let source = compile_focus_tree(plan, layout)?;
    let default_path = format!("generated:{}.txt", plan.id);
    let path = generated_path.unwrap_or(&default_path);
    let source_map = with_source(source.as_bytes(), path, |document| focus_source_map_for_document(document, plan, Some(path)));
    Ok(FocusCompiledSource { source, source_map })
}

pub fn compile_continuous_focus_palette_with_source_map(plan: &ContinuousFocusPalettePlan, generated_path: Option<&str>) -> FocusCompiledSource {
    let source = compile_continuous_focus_palette(plan);
    let default_path = format!("generated:{}.txt", plan.id);
    let path = generated_path.unwrap_or(&default_path);
    let source_map = with_source(source.as_bytes(), path, |document| continuous_focus_source_map_for_document(document, plan, Some(path)));
    FocusCompiledSource { source, source_map }
}

#[allow(dead_code)]
fn unused(_: &HashMap<(), ()>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::{FocusImportOptions, import_focus_trees};

    const SOURCE: &str =
        "focus_tree = {\n\tid = t\n\tfocus = { id = a x = 0 y = 0 }\n\tfocus = { id = b prerequisite = { focus = a } x = 2 y = 1 cost = 5 }\n}\n";

    #[test]
    fn a_tree_compiles_and_reimports_to_the_same_ids() {
        let plan = with_source(SOURCE.as_bytes(), "t.txt", |source| import_focus_trees(source, &FocusImportOptions::default()).plans.remove(0));
        let compiled = compile_focus_tree_with_source_map(&plan, None, None).unwrap();
        assert!(compiled.source.starts_with("focus_tree = {\n\tid = t\n"));
        assert!(compiled.source.contains("\tfocus = {\n\t\tid = b\n"));
        assert!(compiled.source.contains("prerequisite = { focus = a }"));
        assert_eq!(compiled.source_map.mappings.iter().map(|m| m.focus_id.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(compiled.source_map.generated_path, "generated:t.txt");
    }

    #[test]
    fn costs_are_numbers_or_safe_constants() {
        assert_eq!(focus_cost_text(&FocusCost::Number(10.0)).unwrap(), "10");
        assert_eq!(focus_cost_text(&FocusCost::Number(1.5)).unwrap(), "1.5");
        assert_eq!(focus_cost_text(&FocusCost::Constant("@focus_cost_standard".into())).unwrap(), "@focus_cost_standard");
        assert_eq!(focus_cost_text(&FocusCost::Constant("5 }".into())).unwrap_err().code, "FOCUS_COST_INVALID");
        assert_eq!(focus_cost_text(&FocusCost::Number(f64::NAN)).unwrap_err().code, "FOCUS_COST_INVALID");
    }

    #[test]
    fn planner_only_passthrough_is_refused() {
        assert!(starts_with_planner_only_field("  Hidden = yes"));
        assert!(starts_with_planner_only_field("crisis=no"));
        assert!(!starts_with_planner_only_field("hidden_thing = yes"));
    }
}
