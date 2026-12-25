//! `renumber_map_entity`: a province, state or strategic region takes another id, with every file
//! that names it. Ported from `src/hoi4_agent_tools/map/operations.ts` (`renumberMapping`,
//! `remapExternalScriptReferences`, `renameLocalisationKeys`, `remapBuildingPositionStateIds`,
//! `remapWeatherPositionRegionIds`, `applyRenumberMapEntity`, `renumberStates`).

use std::collections::{BTreeMap, BTreeSet};

use hoi4_engine::symbol_index::reader::{Block, Entry, Value as Node};
use serde_json::json;

use super::Op;
use super::localisation::{LocalisationSource, localisation_files};
use super::merge::{ProvinceIds, remap_reference_files};
use super::split_state::contiguous;
use crate::landmass::text::number_text;
use crate::model::{MapError, MapIndex};
use crate::parse::script::with_script;
use crate::write::changes::{Changes, current_index, file_by_display};
use crate::write::plan::replace_delimited_fields;
use crate::write::source::{Encoding, Replacement, ScriptSource, TableSource, encode};
use crate::write::state::{PatchFields, clone_state, commit_region, commit_state, patch_region, unique_sorted};

/// Old id to new id, in the order the TypeScript map holds them.
pub type IdMapping = Vec<(i64, i64)>;

fn mapped(mapping: &IdMapping, id: i64) -> Option<i64> {
    mapping.iter().find(|entry| entry.0 == id).map(|entry| entry.1)
}

/// `renumberMapping`.
fn renumber_mapping(existing: &[i64], op: &Op, entity: &str, from: i64, to: i64) -> Result<IdMapping, MapError> {
    if !existing.contains(&from) {
        return Err(MapError::plain("MAP_ENTITY_ID_NOT_FOUND", format!("{entity} {from} does not exist")));
    }
    if from == to {
        return Err(MapError::plain("MAP_ENTITY_ID_UNCHANGED", format!("{entity} already uses ID {to}")));
    }
    let occupied = existing.contains(&to);
    if occupied && op.raw["collision"].as_str() == Some("reject") {
        return Err(MapError::plain("MAP_ENTITY_ID_COLLISION", format!("{entity} ID {to} already exists")));
    }
    let mut mapping = vec![(from, to)];
    if occupied {
        mapping.push((to, from));
    }
    Ok(mapping)
}

fn reference_keys(entity: &str) -> &'static [&'static str] {
    match entity {
        "province" => &["province", "province_id", "start_province", "target_province"],
        "state" => &["state", "state_id", "start_state", "target_state", "owns_state", "controls_state", "transfer_state", "transfer_state_to"],
        _ => &["strategic_region", "strategic_region_id"],
    }
}

fn external_script_file(relative_path: &str) -> bool {
    const FOLDERS: [&str; 8] = [
        "events/",
        "common/national_focus/",
        "common/decisions/",
        "common/scripted_effects/",
        "common/scripted_triggers/",
        "common/on_actions/",
        "common/ideas/",
        "common/characters/",
    ];
    let inside = |folder: &str| relative_path.strip_prefix(folder).is_some_and(|rest| rest.len() > 4 && rest.ends_with(".txt"));
    FOLDERS.iter().any(|folder| inside(folder)) || inside("history/countries/")
}

/// The typed references of a block, as `(start, end, key, id text)` of the value.
fn collect_references<'a>(block: &'a Block<'_>, keys: &[&str], found: &mut Vec<(usize, usize, &'a str, &'a str)>) {
    for entry in &block.entries {
        match entry {
            Entry::Block(block) => collect_references(block, keys, found),
            Entry::Scalar(_) => {}
            Entry::Assignment(assignment) => match &assignment.value {
                Node::Block(block) => collect_references(block, keys, found),
                Node::Scalar(value) => {
                    let text: &str = &value.value;
                    if keys.contains(&assignment.key.value.as_ref()) && !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
                        found.push((value.start as usize, value.end as usize, &assignment.key.value, text));
                    }
                }
            },
        }
    }
}

/// `remapExternalScriptReferences`.
fn remap_external_references(index: &MapIndex, changes: &mut Changes, mapping: &IdMapping, entity: &str, operation_id: &str) -> Result<(), MapError> {
    let keys = reference_keys(entity);
    for file in &index.files {
        if file.shadowed_by.is_some() || !external_script_file(&file.relative_path) {
            continue;
        }
        let replacements = with_script(&file.bytes, &file.display_path, |script| {
            let diagnostics = script.diagnostics();
            if diagnostics.iter().any(|d| d.severity.blocks()) {
                return Err(MapError::new(
                    "MAP_EXTERNAL_SCRIPT_PARSE_BLOCKED",
                    "A selected external script cannot be safely inspected for typed map references",
                    json!({ "relativePath": file.relative_path, "diagnosticCodes": diagnostics.iter().map(|d| d.code.clone()).collect::<Vec<_>>() }),
                ));
            }
            let mut found = Vec::new();
            collect_references(script.root(), keys, &mut found);
            let mut replacements = Vec::new();
            for (start, end, key, id) in found {
                let Some(replacement) = id.parse::<i64>().ok().and_then(|id| mapped(mapping, id)) else { continue };
                let kind = crate::model::root_kind_name(file.root_kind);
                if kind != "mod" && kind != "fixture" {
                    return Err(MapError::new(
                        "MAP_EXTERNAL_REFERENCE_READ_ONLY",
                        "A typed external map reference is owned by a read-only source",
                        json!({ "relativePath": file.relative_path, "rootKind": kind, "key": key, "id": id }),
                    ));
                }
                replacements.push(Replacement::new(start, end, replacement.to_string()));
            }
            Ok(replacements)
        })?;
        if !replacements.is_empty() {
            let bytes = ScriptSource::from_bytes(&file.bytes, &file.display_path).apply(&replacements)?;
            changes.add_text(&file.relative_path, bytes, operation_id);
        }
    }
    Ok(())
}

/// `renameLocalisationKeys`. `orphaned` keys belong to entities that no longer exist: a rename may
/// take them over, and their entries in the mod's files are removed.
fn rename_localisation_keys(
    index: &MapIndex,
    changes: &mut Changes,
    keys: &[(String, String)],
    operation_id: &str,
    orphaned: &BTreeSet<String>,
) -> Result<(), MapError> {
    if keys.is_empty() {
        return Ok(());
    }
    let new_key = |key: &str| keys.iter().find(|entry| entry.0 == key).map(|entry| entry.1.as_str());
    // Only files that hold one of the names are parsed.
    let wanted: Vec<&str> = keys.iter().flat_map(|(from, to)| [from.as_str(), to.as_str()]).chain(orphaned.iter().map(String::as_str)).collect();
    let holds = |bytes: &[u8]| wanted.iter().any(|key| !key.is_empty() && bytes.windows(key.len()).any(|w| w == key.as_bytes()));
    let sources: Vec<LocalisationSource<'_>> = localisation_files(index).filter(|file| holds(&file.bytes)).map(LocalisationSource::of).collect();
    for (from, to) in keys {
        let taken = sources.iter().any(|source| source.entries.iter().any(|entry| &entry.key == to));
        if taken && new_key(to).is_none() && !orphaned.contains(to) {
            return Err(MapError::new("MAP_LOCALISATION_KEY_COLLISION", format!("Localisation key {to} already exists"), json!({ "from": from, "to": to })));
        }
    }
    for source in &sources {
        if crate::model::root_kind_name(source.file.root_kind) != "mod" {
            continue;
        }
        let text = source.text.as_str();
        let mut replacements: Vec<(usize, usize, String)> = Vec::new();
        for entry in &source.entries {
            let (start, end) = (entry.start as usize, entry.end as usize);
            let replacement = new_key(&entry.key);
            if orphaned.contains(&entry.key) && replacement.is_none() {
                // The orphaned entry goes, with its line break, so the renamed key is the only one.
                source.require_safe()?;
                let after = &text[end..];
                let line_break = if after.starts_with("\r\n") { 2 } else { usize::from(after.starts_with('\n')) };
                replacements.push((start, end + line_break, String::new()));
                continue;
            }
            let Some(replacement) = replacement else { continue };
            source.require_safe()?;
            let Some(at) = text[start..end].find(&entry.key) else {
                return Err(MapError::new(
                    "MAP_LOCALISATION_KEY_SOURCE_INVALID",
                    format!("Localisation source line does not contain key {}", entry.key),
                    json!({ "file": source.file.display_path, "line": entry.line }),
                ));
            };
            replacements.push((start + at, start + at + entry.key.len(), replacement.to_string()));
        }
        if replacements.is_empty() {
            continue;
        }
        replacements.sort_by_key(|r| r.0);
        let mut cursor = 0;
        let mut output = String::new();
        for (start, end, replacement) in replacements {
            if start < cursor {
                return Err(MapError::plain("MAP_LOCALISATION_REPLACEMENT_OVERLAP", "Map localisation key replacements overlap"));
            }
            output.push_str(&text[cursor..start]);
            output.push_str(&replacement);
            cursor = end;
        }
        output.push_str(&text[cursor..]);
        changes.add(&source.file.relative_path, Some(encode(&output, Encoding::Utf8Bom)?), operation_id, "text/yaml");
    }
    Ok(())
}

/// The first field of position rows replaced: `(document, line, new id)`.
fn patch_position_ids(index: &MapIndex, changes: &mut Changes, rows: &[(usize, usize, i64)], operation_id: &str) -> Result<(), MapError> {
    let documents: BTreeSet<usize> = rows.iter().map(|row| row.0).collect();
    for document in documents {
        let table = TableSource::of(file_by_display(index, &index.documents[document].path)?)?;
        let mut replacements = Vec::new();
        for &(_, line, id) in rows.iter().filter(|row| row.0 == document) {
            let Some(at) = line.checked_sub(1) else { continue };
            let (Some(row), Some(text)) = (table.document.lines.get(at), table.line(at)) else { continue };
            let fields = BTreeMap::from([(0, number_text(id as f64)?)]);
            replacements.push((row.start, row.end, replace_delimited_fields(&text, &fields)?));
        }
        if !replacements.is_empty() {
            changes.add_text(&table.relative_path, table.apply(&replacements)?, operation_id);
        }
    }
    Ok(())
}

/// `renumberStates`: the state files, building positions, script references and `STATE_<id>` keys
/// of every mapped state. With `into_holes` the target ids belong to states that no longer exist.
pub fn renumber_states(
    base: &MapIndex,
    changes: &mut Changes,
    index: &MapIndex,
    mapping: &IdMapping,
    operation_id: &str,
    rename_localisation: bool,
    into_holes: bool,
) -> Result<(), MapError> {
    let mut keys: Vec<(String, String)> = Vec::new();
    for &(from, to) in mapping {
        let Some(state) = index.state(from) else {
            return Err(MapError::plain("MAP_ENTITY_ID_NOT_FOUND", format!("State {from} does not exist")));
        };
        let mut data = clone_state(state);
        data.id = to;
        let standard = state.name == format!("STATE_{from}");
        if standard {
            data.name = format!("STATE_{to}");
            keys.push((state.name.clone(), data.name.clone()));
        }
        let fields = PatchFields { id: true, name: standard, ..PatchFields::default() };
        commit_state(index, changes, state, &data, fields, operation_id, None, false)?;
    }
    let rows: Vec<(usize, usize, i64)> =
        index.building_positions.iter().filter_map(|record| mapped(mapping, record.state_id).map(|id| (record.document, record.line, id))).collect();
    patch_position_ids(index, changes, &rows, operation_id)?;
    remap_external_references(index, changes, mapping, "state", operation_id)?;
    if rename_localisation {
        let orphaned: BTreeSet<String> = if into_holes { mapping.iter().map(|&(_, to)| format!("STATE_{to}")).collect() } else { BTreeSet::new() };
        rename_localisation_keys(&current_index(base, changes)?, changes, &keys, operation_id, &orphaned)?;
    }
    Ok(())
}

/// `applyRenumberMapEntity`.
pub fn apply_renumber_map_entity(base: &MapIndex, changes: &mut Changes, op: &Op) -> Result<(), MapError> {
    let index = current_index(base, changes)?;
    let integer = |key: &str| op.raw[key].as_f64().filter(|v| v.fract() == 0.0 && v.abs() <= 9_007_199_254_740_991.0).map(|v| v as i64);
    let (Some(from), Some(to)) = (integer("fromId"), integer("toId")) else {
        return Err(MapError::plain("MAP_ENTITY_ID_INVALID", "Map IDs must be safe integers"));
    };
    let entity = op.raw["entity"].as_str().unwrap_or_default();
    let in_range = if entity == "province" { from >= 0 && to >= 0 } else { from > 0 && to > 0 };
    if !in_range {
        return Err(MapError::plain("MAP_ENTITY_ID_INVALID", "Map entity ID is outside its valid range"));
    }
    let rename = op.raw["renameLocalisation"].as_bool().unwrap_or(true);
    if entity == "province" {
        let existing: Vec<i64> = index.definitions.iter().map(|d| d.id).collect();
        let mapping = renumber_mapping(&existing, op, entity, from, to)?;
        let projected: BTreeSet<i64> = existing.iter().map(|&id| mapped(&mapping, id).unwrap_or(id)).collect();
        if !contiguous(&projected, 0) {
            return Err(MapError::new(
                "MAP_PROVINCE_ID_GAP",
                "Province renumbering must preserve the contiguous zero-based ID table; use the default swap when the target is occupied",
                json!({ "projectedIds": projected }),
            ));
        }
        let mut updates = BTreeMap::new();
        for &(old, new) in &mapping {
            let Some(definition) = index.definition(old) else {
                return Err(MapError::plain("MAP_ENTITY_ID_NOT_FOUND", format!("Province {old} does not exist")));
            };
            let mut updated = definition.clone();
            updated.id = new;
            updates.insert(old, updated);
        }
        let (path, bytes) = super::provinces::patch_definitions(&index, &updates, &BTreeSet::new())?;
        changes.add_text(&path, bytes, &op.id);
        let ids: ProvinceIds = mapping.iter().copied().collect();
        for state in &index.states {
            let mut data = clone_state(state);
            let fields = super::merge::remap_state_data(&mut data, &ids);
            if fields.provinces || fields.victory_points || fields.buildings {
                commit_state(&index, changes, state, &data, fields, &op.id, None, false)?;
            }
        }
        for region in &index.regions {
            if !region.provinces.iter().any(|id| ids.contains_key(id)) {
                continue;
            }
            let provinces: Vec<i64> = region.provinces.iter().map(|id| ids.get(id).copied().unwrap_or(*id)).collect();
            commit_region(&index, changes, region, &unique_sorted(&provinces), &op.id)?;
        }
        remap_reference_files(&index, changes, &ids, &op.id)?;
        remap_external_references(&index, changes, &mapping, entity, &op.id)?;
        if rename {
            let mut keys = Vec::new();
            for &(old, new) in &mapping {
                keys.push((format!("PROV{old}"), format!("PROV{new}")));
                keys.push((format!("VICTORY_POINTS_{old}"), format!("VICTORY_POINTS_{new}")));
            }
            rename_localisation_keys(&current_index(base, changes)?, changes, &keys, &op.id, &BTreeSet::new())?;
        }
        return Ok(());
    }
    if entity == "state" {
        let existing: Vec<i64> = index.states.iter().map(|s| s.id).collect();
        let mapping = renumber_mapping(&existing, op, entity, from, to)?;
        return renumber_states(base, changes, &index, &mapping, &op.id, rename, false);
    }
    let existing: Vec<i64> = index.regions.iter().map(|r| r.id).collect();
    let mapping = renumber_mapping(&existing, op, entity, from, to)?;
    let projected: BTreeSet<i64> = existing.iter().map(|&id| mapped(&mapping, id).unwrap_or(id)).collect();
    if !contiguous(&projected, 1) {
        return Err(MapError::new(
            "MAP_STRATEGIC_REGION_ID_GAP",
            "Strategic-region renumbering must preserve the contiguous one-based ID table; use the default swap when the target is occupied",
            json!({ "projectedIds": projected }),
        ));
    }
    let mut keys = Vec::new();
    for &(old, new) in &mapping {
        let Some(region) = index.region(old) else {
            return Err(MapError::plain("MAP_ENTITY_ID_NOT_FOUND", format!("Strategic region {old} does not exist")));
        };
        let standard = region.name == format!("STRATEGICREGION_{old}");
        let name = format!("STRATEGICREGION_{new}");
        if standard {
            keys.push((region.name.clone(), name.clone()));
        }
        let file = file_by_display(&index, &region.path)?;
        let bytes = patch_region(&ScriptSource::of(file), &region.provinces, Some(new), standard.then_some(name.as_str()), false)?;
        changes.add_text(&file.relative_path, bytes, &op.id);
    }
    let rows: Vec<(usize, usize, i64)> =
        index.weather_positions.iter().filter_map(|record| mapped(&mapping, record.strategic_region_id).map(|id| (record.document, record.line, id))).collect();
    patch_position_ids(&index, changes, &rows, &op.id)?;
    remap_external_references(&index, changes, &mapping, entity, &op.id)?;
    if rename {
        rename_localisation_keys(&current_index(base, changes)?, changes, &keys, &op.id, &BTreeSet::new())?;
    }
    Ok(())
}
