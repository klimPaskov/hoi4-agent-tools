//! Targeted rewrites of a focus source: only the fields a plan changed are replaced, everything
//! else keeps its bytes.
//!
//! Ported from `src/hoi4_agent_tools/focus/source-update.ts`. Reading, the rewrite guard and the
//! byte-preserving replacement are those of the script writers (`hoi4_script_write::source`).

use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use hoi4_script_write::source::{Block, Decoded, Entry, Replacement, Source, Value, WriteError, apply_replacements};
use serde_json::{Value as Json, json};

use crate::compiler::{
    compile_continuous_focus_block, compile_continuous_focus_palette, compile_focus_block, compile_focus_tree, focus_cost_text, focus_trigger_block_text,
};
use crate::error::ServiceError;
use crate::model::*;

/// The fields of one plan object, in the order the rewrite visits them.
type Fields = Vec<(&'static str, Json)>;

fn refused(error: WriteError) -> ServiceError {
    ServiceError::new(&error.code, error.message).with_details(Json::Object(error.details))
}

fn refusal(code: &str, message: impl Into<String>) -> ServiceError {
    ServiceError::new(code, message)
}

/// The assignments of `key` in a block.
fn entries_of<'b, 'a>(block: &'b Block<'a>, key: &str) -> Vec<&'b Entry<'a>> {
    block.assignments().filter(|entry| entry.key.value == key).collect()
}

fn block_value<'b, 'a>(entry: &'b Entry<'a>) -> Option<&'b Block<'a>> {
    match &entry.value {
        Value::Block(block) => Some(block),
        Value::Scalar(_) => None,
    }
}

fn named_block<'b, 'a>(root: &'b Block<'a>, key: &str, id: &str) -> Option<(&'b Entry<'a>, &'b Block<'a>)> {
    entries_of(root, key)
        .into_iter()
        .filter_map(|entry| block_value(entry).map(|block| (entry, block)))
        .find(|(_, block)| block.first_scalar("id").is_some_and(|scalar| scalar.value == id))
}

/// The focuses of a block by id, in the order of their first definition; a later definition of an
/// id replaces the earlier one.
struct FocusEntries<'b, 'a> {
    ordered: Vec<(String, &'b Entry<'a>)>,
    by_id: HashMap<String, usize>,
}

impl<'b, 'a> FocusEntries<'b, 'a> {
    fn of(block: &'b Block<'a>) -> Self {
        let mut ordered: Vec<(String, &'b Entry<'a>)> = Vec::new();
        let mut by_id: HashMap<String, usize> = HashMap::new();
        for entry in entries_of(block, "focus") {
            let Some(id) = block_value(entry).and_then(|inner| inner.first_scalar("id")).map(|scalar| scalar.value.to_string()) else { continue };
            match by_id.get(&id) {
                Some(&at) => ordered[at].1 = entry,
                None => {
                    by_id.insert(id.clone(), ordered.len());
                    ordered.push((id, entry));
                }
            }
        }
        Self { ordered, by_id }
    }

    fn get(&self, id: &str) -> Option<&'b Entry<'a>> {
        self.by_id.get(id).map(|&at| self.ordered[at].1)
    }
}

fn raw_projection(entries: &[RawPassthroughEntry]) -> Json {
    Json::Array(entries.iter().map(|entry| json!({ "kind": entry.kind, "key": entry.key, "order": entry.order, "text": entry.text })).collect())
}

fn text_projection(text: &str, referenced_focus_ids: &[String]) -> Json {
    let mut ids = referenced_focus_ids.to_vec();
    ids.sort_by(|a, b| compare_code_units(a, b));
    json!({ "text": text, "referencedFocusIds": ids })
}

fn raw_block_projection(block: Option<&RawClausewitzBlock>) -> Json {
    block.map_or(Json::Null, |block| text_projection(&block.text, &block.referenced_focus_ids))
}

fn trigger_projection(focus: &FocusNodePlan, field: &str) -> Json {
    focus_trigger_block_text(focus, field).map_or(Json::Null, |text| text_projection(&text, &[]))
}

fn focus_field_projections(focus: &FocusNodePlan) -> Fields {
    let icons: Vec<Json> = focus
        .icons
        .iter()
        .map(|icon| match icon {
            FocusIcon::Static { sprite, .. } => json!({ "kind": "static", "sprite": sprite, "trigger": null }),
            FocusIcon::Dynamic { sprite, trigger, .. } => {
                json!({ "kind": "dynamic", "sprite": sprite, "trigger": raw_block_projection(trigger.as_ref()) })
            }
        })
        .collect();
    let prerequisites: Vec<Json> = focus
        .prerequisites
        .groups
        .iter()
        .map(|group| json!({ "operator": group.operator, "focusIds": group.focus_ids, "rawPassthrough": raw_projection(&group.raw_passthrough) }))
        .collect();
    vec![
        ("icon", Json::Array(icons)),
        ("prerequisite", Json::Array(prerequisites)),
        ("mutually_exclusive", json!(focus.mutually_exclusive)),
        ("available", trigger_projection(focus, "available")),
        ("bypass", raw_block_projection(focus.bypass.as_ref())),
        ("allow_branch", trigger_projection(focus, "allow_branch")),
        ("search_filters", json!(focus.filters)),
        ("ai_will_do", raw_block_projection(focus.ai.raw.as_ref())),
        ("completion_reward", raw_block_projection(focus.completion_reward.as_ref())),
    ]
}

fn country_projection(assignment: Option<&FocusCountryAssignment>) -> Json {
    assignment.map_or(Json::Null, |assignment| json!({ "raw": raw_block_projection(Some(&assignment.raw)) }))
}

fn tree_field_projections(plan: &FocusTreePlan) -> Fields {
    vec![
        ("id", json!(plan.id)),
        ("country", country_projection(plan.country_assignment.as_ref())),
        ("default", json!(plan.default)),
        ("shared_focus", json!(plan.shared_focus_ids)),
        ("continuous_focus_position", json!(plan.continuous_focus_position)),
        ("initial_show_position", raw_block_projection(plan.initial_show_position.as_ref())),
    ]
}

fn palette_field_projections(plan: &ContinuousFocusPalettePlan) -> Fields {
    vec![
        ("id", json!(plan.id)),
        ("country", country_projection(plan.country_assignment.as_ref())),
        ("default", json!(plan.default)),
        ("reset_on_civilwar", json!(plan.reset_on_civil_war)),
        ("position", json!(plan.position)),
    ]
}

/// The keys whose projection differs; both lists come from the same function.
fn changed_keys(current: &Fields, target: &Fields) -> Vec<&'static str> {
    current.iter().zip(target).filter(|(before, after)| before.1 != after.1).map(|(_, after)| after.0).collect()
}

fn replacement(start: usize, end: usize, text: String, description: String) -> Replacement {
    Replacement { start, end, text, description }
}

/// The compiled text a replacement takes its new fields from.
struct Compiled<'s, 'b, 'a> {
    source: &'s Source<'s>,
    block: &'b Block<'a>,
}

fn targeted_assignment_replacements(
    source: &Source<'_>,
    source_block: &Block<'_>,
    compiled: &Compiled<'_, '_, '_>,
    keys: &[&str],
    insertion_indent: &str,
    description: &str,
) -> Result<Vec<Replacement>, ServiceError> {
    let Some(close) = source.close_range(source_block) else {
        return Err(refusal("FOCUS_SOURCE_BLOCK_UNCLOSED", format!("Cannot patch unclosed {description}")));
    };
    let newline = source.newline();
    let commented = |entry: &Entry<'_>| source.text()[source.entry_range(entry)].contains('#');
    let desired_text = |entry: &Entry<'_>| compiled.source.text()[compiled.source.entry_range(entry)].to_string();
    let mut replacements = Vec::new();
    let mut insertions: Vec<String> = Vec::new();
    for &key in keys {
        let current = entries_of(source_block, key);
        let target = entries_of(compiled.block, key);
        let paired = current.len().min(target.len());
        for (existing, desired) in current.iter().zip(&target) {
            if commented(existing) {
                return Err(refusal("FOCUS_UNSAFE_COMMENTED_REWRITE", format!("Refusing to rewrite commented {key} in {description}"))
                    .with_details(json!({ "key": key })));
            }
            let range = source.entry_range(existing);
            replacements.push(replacement(range.start, range.end, desired_text(desired), format!("Update {key} in {description}")));
        }
        for existing in current.iter().skip(paired) {
            if commented(existing) {
                return Err(refusal("FOCUS_UNSAFE_COMMENTED_REWRITE", format!("Refusing to remove commented {key} in {description}"))
                    .with_details(json!({ "key": key })));
            }
            let range = source.entry_range(existing);
            replacements.push(replacement(range.start, range.end, String::new(), format!("Remove {key} from {description}")));
        }
        insertions.extend(target.iter().skip(paired).map(|desired| desired_text(desired)));
    }
    if !insertions.is_empty() {
        let joined = insertions.iter().map(|entry| format!("{insertion_indent}{}", entry.replace('\n', newline))).collect::<Vec<_>>().join(newline);
        let closing_indent = &insertion_indent[..insertion_indent.len().saturating_sub(1)];
        replacements.push(replacement(close.start, close.start, format!("{newline}{joined}{newline}{closing_indent}"), format!("Add fields to {description}")));
    }
    Ok(replacements)
}

fn scalar_values(focus: &FocusNodePlan, placed: &HashMap<&str, (i64, i64)>) -> Result<[(&'static str, Option<String>); 5], ServiceError> {
    let (x, y, relative) = match &focus.position {
        FocusPosition::Auto { .. } => {
            let Some(&(x, y)) = placed.get(focus.id.as_str()) else {
                return Err(refusal("FOCUS_LAYOUT_REQUIRED", format!("Automatic focus {} has no layout position", focus.id)));
            };
            (x, y, None)
        }
        FocusPosition::Fixed { x, y, .. } => (*x, *y, None),
        FocusPosition::Relative { x, y, relative_to, .. } => (*x, *y, Some(relative_to.clone())),
    };
    let cost = focus.cost.as_ref().map(focus_cost_text).transpose()?;
    Ok([("id", Some(focus.id.clone())), ("x", Some(x.to_string())), ("y", Some(y.to_string())), ("relative_position_id", relative), ("cost", cost)])
}

/// The scalar fields of one focus, or `None` when they cannot be patched in place.
fn scalar_replacements(
    source: &Source<'_>,
    entry: &Entry<'_>,
    current_focus: &FocusNodePlan,
    focus: &FocusNodePlan,
    placed: &HashMap<&str, (i64, i64)>,
) -> Result<Option<Vec<Replacement>>, ServiceError> {
    let Some(block) = block_value(entry) else { return Ok(None) };
    let Some(close) = source.close_range(block) else { return Ok(None) };
    let newline = source.newline();
    let mut replacements = Vec::new();
    let mut insertions: Vec<String> = Vec::new();
    for (key, desired) in scalar_values(focus, placed)? {
        // An unchanged cost keeps its source spelling, and a cost the plan does not model stays.
        if key == "cost" && current_focus.cost == focus.cost {
            continue;
        }
        let existing = entries_of(block, key);
        if existing.len() > 1 || existing.first().is_some_and(|found| matches!(found.value, Value::Block(_))) {
            return Ok(None);
        }
        let Some(current) = existing.first() else {
            if let Some(desired) = desired {
                insertions.push(format!("{key} = {desired}"));
            }
            continue;
        };
        match desired {
            None => {
                let range = source.entry_range(current);
                replacements.push(replacement(range.start, range.end, String::new(), format!("Remove {key} from focus {}", focus.id)));
            }
            Some(desired) => {
                if let Value::Scalar(scalar) = &current.value
                    && scalar.value != desired.as_str()
                {
                    let description = format!("Update {key} for focus {}", focus.id);
                    replacements.push(replacement(scalar.start as usize, scalar.end as usize, desired, description));
                }
            }
        }
    }
    if !insertions.is_empty() {
        let joined = insertions.iter().map(|line| format!("\t\t{line}")).collect::<Vec<_>>().join(newline);
        let description = format!("Add scalar fields to focus {}", focus.id);
        replacements.push(replacement(close.start, close.start, format!("{newline}{joined}{newline}\t"), description));
    }
    Ok(Some(replacements))
}

/// The rewritten file, or `None` when nothing is replaced and the file stays byte for byte.
fn apply(source: &Source<'_>, replacements: &[Replacement]) -> Result<Option<Vec<u8>>, ServiceError> {
    if replacements.is_empty() {
        return Ok(None);
    }
    apply_replacements(source, replacements).map(|(_, bytes)| Some(bytes)).map_err(refused)
}

/// Adds a whole compiled block at the end of the file.
fn appended(source: &Source<'_>, compiled: &str, description: String) -> Result<Option<Vec<u8>>, ServiceError> {
    let text = source.text();
    let newline = source.newline();
    let separator = if text.ends_with('\n') || text.ends_with('\r') { "" } else { newline };
    apply(source, &[replacement(text.len(), text.len(), format!("{separator}{compiled}{newline}"), description)])
}

/// The file after the rewrite of one focus tree, `None` when it stays as it is.
pub fn update_focus_tree_source(
    source: &Source<'_>,
    current_plan: Option<&FocusTreePlan>,
    target_plan: &FocusTreePlan,
    layout: &FocusLayoutResult,
) -> Result<Option<Vec<u8>>, ServiceError> {
    let root = &source.document.root;
    let existing = named_block(root, "focus_tree", &target_plan.id).or_else(|| current_plan.and_then(|plan| named_block(root, "focus_tree", &plan.id)));
    let newline = source.newline();
    let compiled_tree = compile_focus_tree(target_plan, Some(layout))?.replace('\n', newline);
    let (Some((_, tree_block)), Some(current_plan)) = (existing, current_plan) else {
        return appended(source, &compiled_tree, format!("Add focus tree {}", target_plan.id));
    };
    if raw_projection(&current_plan.raw_passthrough) != raw_projection(&target_plan.raw_passthrough) {
        return Err(refusal("FOCUS_UNSAFE_RAW_TREE_REWRITE", "Unknown or raw tree fields cannot be regenerated safely; patch their source ranges explicitly"));
    }
    let decoded = Decoded::new(compiled_tree.as_bytes());
    let compiled_source = Source::new(&decoded, &format!("compiled:{}", target_plan.id));
    let Some((_, compiled_block)) = named_block(&compiled_source.document.root, "focus_tree", &target_plan.id) else {
        return Err(refusal("FOCUS_COMPILE_INVALID", "Compiled focus tree cannot be reparsed safely"));
    };
    let mut replacements = targeted_assignment_replacements(
        source,
        tree_block,
        &Compiled { source: &compiled_source, block: compiled_block },
        &changed_keys(&tree_field_projections(current_plan), &tree_field_projections(target_plan)),
        "\t",
        &format!("focus tree {}", target_plan.id),
    )?;
    let current_by_id: HashMap<&str, &FocusNodePlan> = current_plan.focuses.iter().map(|focus| (focus.id.as_str(), focus)).collect();
    let target_ids: HashSet<&str> = target_plan.focuses.iter().map(|focus| focus.id.as_str()).collect();
    let placed: HashMap<&str, (i64, i64)> = layout.nodes.iter().map(|node| (node.id.as_str(), (node.x, node.y))).collect();
    let entries = FocusEntries::of(tree_block);
    for (id, entry) in &entries.ordered {
        if target_ids.contains(id.as_str()) {
            continue;
        }
        let range = source.entry_range(entry);
        replacements.push(replacement(range.start, range.end, String::new(), format!("Remove focus {id}")));
    }
    let mut additions: Vec<String> = Vec::new();
    for target in &target_plan.focuses {
        let (Some(&current), Some(entry)) = (current_by_id.get(target.id.as_str()), entries.get(&target.id)) else {
            additions.push(compile_focus_block(target, Some(layout))?.replace('\n', newline));
            continue;
        };
        if raw_projection(&current.raw_passthrough) != raw_projection(&target.raw_passthrough) {
            return Err(refusal("FOCUS_UNSAFE_RAW_FIELD_REWRITE", format!("Unknown or raw fields in focus {} cannot be regenerated safely", target.id))
                .with_details(json!({ "focusId": target.id })));
        }
        let keys = changed_keys(&focus_field_projections(current), &focus_field_projections(target));
        if !keys.is_empty() {
            let text = compile_focus_block(target, Some(layout))?;
            let decoded = Decoded::new(text.as_bytes());
            let compiled_focus = Source::new(&decoded, &format!("compiled:{}", target.id));
            let Some(compiled_block) = entries_of(&compiled_focus.document.root, "focus").first().copied().and_then(block_value) else {
                return Err(refusal("FOCUS_COMPILE_INVALID", format!("Compiled focus {} cannot be reparsed safely", target.id)));
            };
            let Some(source_block) = block_value(entry) else {
                return Err(refusal("FOCUS_SOURCE_BLOCK_INVALID", format!("Focus {} source is not a block", target.id)));
            };
            replacements.extend(targeted_assignment_replacements(
                source,
                source_block,
                &Compiled { source: &compiled_focus, block: compiled_block },
                &keys,
                "\t\t",
                &format!("focus {}", target.id),
            )?);
        }
        let Some(scalars) = scalar_replacements(source, entry, current, target, &placed)? else {
            return Err(refusal(
                "FOCUS_UNSAFE_SCALAR_REWRITE",
                format!("Focus {} scalar fields cannot be patched without replacing unknown source", target.id),
            )
            .with_details(json!({ "focusId": target.id })));
        };
        replacements.extend(scalars);
    }
    if !additions.is_empty() {
        let Some(close) = source.close_range(tree_block) else {
            return Err(refusal("FOCUS_TREE_UNCLOSED", format!("Focus tree {} is unclosed", target_plan.id)));
        };
        let joined = additions.join(&format!("{newline}{newline}"));
        let description = format!("Add focuses to {}", target_plan.id);
        replacements.push(replacement(close.start, close.start, format!("{newline}{joined}{newline}"), description));
    }
    apply(source, &replacements)
}

/// The targeted update of one `continuous_focus_palette` block.
pub fn update_continuous_focus_palette_source(
    source: &Source<'_>,
    current_plan: Option<&ContinuousFocusPalettePlan>,
    target_plan: &ContinuousFocusPalettePlan,
) -> Result<Option<Vec<u8>>, ServiceError> {
    const KEY: &str = "continuous_focus_palette";
    let root = &source.document.root;
    let existing = named_block(root, KEY, &target_plan.id).or_else(|| current_plan.and_then(|plan| named_block(root, KEY, &plan.id)));
    let newline = source.newline();
    let compiled_palette = compile_continuous_focus_palette(target_plan).replace('\n', newline);
    let (Some((_, palette_block)), Some(current_plan)) = (existing, current_plan) else {
        return appended(source, &compiled_palette, format!("Add continuous focus palette {}", target_plan.id));
    };
    if raw_projection(&current_plan.raw_passthrough) != raw_projection(&target_plan.raw_passthrough) {
        return Err(refusal("FOCUS_UNSAFE_RAW_PALETTE_REWRITE", "Unknown or raw continuous-palette fields cannot be regenerated safely"));
    }
    let decoded = Decoded::new(compiled_palette.as_bytes());
    let compiled_source = Source::new(&decoded, &format!("compiled:{}", target_plan.id));
    let Some((_, compiled_block)) = named_block(&compiled_source.document.root, KEY, &target_plan.id) else {
        return Err(refusal("FOCUS_COMPILE_INVALID", format!("Compiled continuous focus palette {} cannot be reparsed safely", target_plan.id)));
    };
    let mut replacements = targeted_assignment_replacements(
        source,
        palette_block,
        &Compiled { source: &compiled_source, block: compiled_block },
        &changed_keys(&palette_field_projections(current_plan), &palette_field_projections(target_plan)),
        "\t",
        &format!("continuous focus palette {}", target_plan.id),
    )?;
    let current_by_id: HashMap<&str, &ContinuousFocusDefinition> = current_plan.focuses.iter().map(|focus| (focus.id.as_str(), focus)).collect();
    let target_ids: HashSet<&str> = target_plan.focuses.iter().map(|focus| focus.id.as_str()).collect();
    let entries = FocusEntries::of(palette_block);
    for (id, entry) in &entries.ordered {
        if !target_ids.contains(id.as_str()) {
            let range = source.entry_range(entry);
            replacements.push(replacement(range.start, range.end, String::new(), format!("Remove continuous focus {id}")));
        }
    }
    let mut additions: Vec<String> = Vec::new();
    for target in &target_plan.focuses {
        let existing_focus = entries.get(&target.id).and_then(block_value);
        let (Some(&current), Some(source_block)) = (current_by_id.get(target.id.as_str()), existing_focus) else {
            additions.push(compile_continuous_focus_block(target).replace('\n', newline));
            continue;
        };
        if raw_projection(&current.raw_passthrough) != raw_projection(&target.raw_passthrough) {
            return Err(refusal(
                "FOCUS_UNSAFE_RAW_FIELD_REWRITE",
                format!("Unknown or raw fields in continuous focus {} cannot be regenerated safely", target.id),
            )
            .with_details(json!({ "focusId": target.id })));
        }
        if current.icons != target.icons {
            let text = compile_continuous_focus_block(target);
            let decoded = Decoded::new(text.as_bytes());
            let compiled_focus = Source::new(&decoded, &format!("compiled:{}", target.id));
            let Some(compiled_block) = entries_of(&compiled_focus.document.root, "focus").first().copied().and_then(block_value) else {
                return Err(refusal("FOCUS_COMPILE_INVALID", format!("Compiled continuous focus {} cannot be reparsed safely", target.id)));
            };
            replacements.extend(targeted_assignment_replacements(
                source,
                source_block,
                &Compiled { source: &compiled_focus, block: compiled_block },
                &["icon"],
                "\t\t",
                &format!("continuous focus {}", target.id),
            )?);
        }
    }
    if !additions.is_empty() {
        let Some(close) = source.close_range(palette_block) else {
            return Err(refusal("FOCUS_PALETTE_UNCLOSED", format!("Continuous focus palette {} is unclosed", target_plan.id)));
        };
        let joined = additions.join(&format!("{newline}{newline}"));
        let description = format!("Add continuous focuses to {}", target_plan.id);
        replacements.push(replacement(close.start, close.start, format!("{newline}{joined}{newline}"), description));
    }
    apply(source, &replacements)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::{FocusImportOptions, import_focus_trees, with_source};

    #[test]
    fn a_moved_focus_changes_only_its_coordinate() {
        let text = "focus_tree = {\n\tid = t\n\t# kept\n\tfocus = { id = a x = 0 y = 0 }\n}\n";
        let current = with_source(text.as_bytes(), "t.txt", |source| import_focus_trees(source, &FocusImportOptions::default()).plans.remove(0));
        let mut target = current.clone();
        target.focuses[0].position = FocusPosition::Fixed { x: 4, y: 0, pinned: false };
        let layout = crate::layout::layout_focus_tree(&target, &FocusLayoutOptions::default()).unwrap();
        let decoded = Decoded::new(text.as_bytes());
        let source = Source::new(&decoded, "t.txt");
        let written = update_focus_tree_source(&source, Some(&current), &target, &layout).unwrap();
        assert_eq!(String::from_utf8(written.unwrap()).unwrap(), text.replace("x = 0", "x = 4"));
    }
}
