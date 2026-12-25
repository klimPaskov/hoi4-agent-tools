//! State and strategic-region files: compiled new, or patched in place.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`StateData`, `StatePatchFields`,
//! `cloneState`, `renderScalarMap`, `renderNumberList`, `renderBuildings`, `blockInsertion`,
//! `compileHistory`, `compileState`, `removeAssignments`, `patchState`, `patchRegion`,
//! `assertDatedStateHistorySafe`, `commitState`, `commitRegion`, `uniqueSorted`, `uniqueStrings`,
//! `isLevelStateBuilding`), commit `b55a8aad`.

use std::collections::BTreeMap;

use hoi4_core::canonical::compare_code_units;
use hoi4_engine::symbol_index::reader::{self, Assignment, Block, Entry, Value as Node};
use serde_json::json;

use super::changes::{Changes, file_by_display};
use super::source::{Replacement, ScriptSource, line_indent};
use crate::landmass::text::{number_text, quote};
use crate::model::{MapError, MapIndex};
use crate::parse::records::{StateRecord, StrategicRegionRecord};
use crate::parse::text::parse_map_date;

/// `StateData`.
#[derive(Clone, Debug, Default)]
pub struct StateData {
    pub id: i64,
    pub name: String,
    pub manpower: f64,
    pub category: String,
    pub provinces: Vec<i64>,
    pub resources: BTreeMap<String, f64>,
    pub owner: Option<String>,
    pub controller: Option<String>,
    pub cores: Vec<String>,
    pub claims: Vec<String>,
    pub victory_points: Vec<(i64, f64)>,
    pub province_buildings: BTreeMap<i64, BTreeMap<String, f64>>,
    pub state_buildings: BTreeMap<String, f64>,
    /// Dated history blocks a new state carries over, as source text.
    pub dated_history: Vec<String>,
}

/// `StatePatchFields`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PatchFields {
    pub id: bool,
    pub name: bool,
    pub manpower: bool,
    pub category: bool,
    pub resources: bool,
    pub provinces: bool,
    pub owner: bool,
    pub controller: bool,
    pub cores: bool,
    pub claims: bool,
    pub victory_points: bool,
    pub buildings: bool,
}

/// `uniqueSorted`.
pub fn unique_sorted(values: &[i64]) -> Vec<i64> {
    let mut out = values.to_vec();
    out.sort_unstable();
    out.dedup();
    out
}

/// `uniqueStrings`.
pub fn unique_strings(values: &[String]) -> Vec<String> {
    let mut out = values.to_vec();
    out.sort_by(|a, b| compare_code_units(a, b));
    out.dedup();
    out
}

/// `LEVEL_STATE_BUILDINGS`.
pub const LEVEL_STATE_BUILDINGS: [&str; 4] = ["infrastructure", "air_base", "anti_air_building", "radar_station"];

/// `isLevelStateBuilding`: a level applies to the whole state; slot buildings are counted.
pub fn is_level_state_building(index: &MapIndex, building: &str) -> bool {
    match index.building_definitions.get(&building.to_string()) {
        Some(definition) => !definition.shares_slots && !definition.provincial,
        None => LEVEL_STATE_BUILDINGS.contains(&building),
    }
}

/// `cloneState`.
pub fn clone_state(state: &StateRecord) -> StateData {
    StateData {
        id: state.id,
        name: state.name.clone(),
        manpower: state.manpower,
        category: state.category.clone(),
        provinces: state.provinces.clone(),
        resources: state.resources.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        owner: state.owner.clone(),
        controller: state.controller.clone(),
        cores: state.cores.clone(),
        claims: state.claims.clone(),
        victory_points: state.victory_points.iter().map(|p| (p.province_id, p.value)).collect(),
        province_buildings: state.province_buildings.iter().map(|(p, values)| (*p, values.iter().map(|(k, v)| (k.clone(), *v)).collect())).collect(),
        state_buildings: state.state_buildings.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        dated_history: Vec::new(),
    }
}

fn sorted_entries(values: &BTreeMap<String, f64>) -> Vec<(&String, f64)> {
    let mut rows: Vec<(&String, f64)> = values.iter().map(|(k, v)| (k, *v)).collect();
    rows.sort_by(|a, b| compare_code_units(a.0, b.0));
    rows
}

/// `renderScalarMap`.
pub fn render_scalar_map(values: &BTreeMap<String, f64>, indent: &str, newline: &str) -> Result<String, MapError> {
    let rows = sorted_entries(values).into_iter().map(|(k, v)| Ok(format!("{indent}\t{k} = {}", number_text(v)?))).collect::<Result<Vec<_>, MapError>>()?;
    Ok(if rows.is_empty() { "{ }".to_string() } else { format!("{{{newline}{}{newline}{indent}}}", rows.join(newline)) })
}

/// `renderNumberList`.
pub fn render_number_list(values: &[i64], indent: &str, newline: &str) -> String {
    let sorted = unique_sorted(values);
    if sorted.is_empty() {
        return "{ }".to_string();
    }
    let joined: Vec<String> = sorted.iter().map(i64::to_string).collect();
    format!("{{{newline}{indent}\t{}{newline}{indent}}}", joined.join(" "))
}

/// `renderBuildings`.
pub fn render_buildings(data: &StateData, indent: &str, newline: &str) -> Result<String, MapError> {
    let mut rows = Vec::new();
    for (k, v) in sorted_entries(&data.state_buildings) {
        rows.push(format!("{indent}\t{k} = {}", number_text(v)?));
    }
    for (province, buildings) in &data.province_buildings {
        let inner =
            sorted_entries(buildings).into_iter().map(|(k, v)| Ok(format!("{indent}\t\t{k} = {}", number_text(v)?))).collect::<Result<Vec<_>, MapError>>()?;
        rows.push(format!("{indent}\t{province} = {{{newline}{}{newline}{indent}\t}}", inner.join(newline)));
    }
    Ok(if rows.is_empty() { "{ }".to_string() } else { format!("{{{newline}{}{newline}{indent}}}", rows.join(newline)) })
}

fn sorted_victory_points(points: &[(i64, f64)]) -> Vec<(i64, f64)> {
    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    sorted
}

/// `compileHistory`.
pub fn compile_history(data: &StateData, indent: &str, newline: &str) -> Result<String, MapError> {
    let mut rows = Vec::new();
    if let Some(owner) = &data.owner {
        rows.push(format!("{indent}\towner = {owner}"));
    }
    if let Some(controller) = &data.controller {
        rows.push(format!("{indent}\tcontroller = {controller}"));
    }
    rows.extend(unique_strings(&data.cores).into_iter().map(|tag| format!("{indent}\tadd_core_of = {tag}")));
    rows.extend(unique_strings(&data.claims).into_iter().map(|tag| format!("{indent}\tadd_claim_by = {tag}")));
    for (province, value) in sorted_victory_points(&data.victory_points) {
        rows.push(format!("{indent}\tvictory_points = {{ {province} {} }}", number_text(value)?));
    }
    if !data.state_buildings.is_empty() || !data.province_buildings.is_empty() {
        rows.push(format!("{indent}\tbuildings = {}", render_buildings(data, &format!("{indent}\t"), newline)?));
    }
    rows.extend(data.dated_history.iter().map(|block| format!("{indent}\t{block}")));
    Ok(if rows.is_empty() { "{ }".to_string() } else { format!("{{{newline}{}{newline}{indent}}}", rows.join(newline)) })
}

/// `compileState`.
pub fn compile_state(data: &StateData, newline: &str) -> Result<Vec<u8>, MapError> {
    let resources = if data.resources.is_empty() { String::new() } else { format!("\tresources = {}", render_scalar_map(&data.resources, "\t", newline)?) };
    let history = compile_history(data, "\t", newline)?;
    let lines = [
        "state = {".to_string(),
        format!("\tid = {}", data.id),
        format!("\tname = {}", quote(&data.name)),
        format!("\tmanpower = {}", number_text(data.manpower)?),
        format!("\tstate_category = {}", data.category),
        resources.trim_end().to_string(),
        format!("\tprovinces = {}", render_number_list(&data.provinces, "\t", newline)),
        format!("\thistory = {history}"),
        "}".to_string(),
    ];
    let text: Vec<String> = lines.into_iter().filter(|line| !line.is_empty()).collect();
    Ok(format!("{}{newline}", text.join(newline)).into_bytes())
}

/// Whether a block has its closing brace; the offset of that brace.
pub fn block_close(text: &str, block: &Block) -> Option<usize> {
    let end = block.end as usize;
    if end == 0 || end > text.len() || text.as_bytes()[end - 1] != b'}' {
        return None;
    }
    let last_end = block.entries.last().map(|entry| match entry {
        Entry::Scalar(s) => s.end,
        Entry::Assignment(a) => a.end(),
        Entry::Block(b) => b.end,
    });
    if last_end.is_some_and(|last| last as usize >= end) {
        return None;
    }
    Some(end - 1)
}

/// `blockInsertion`.
pub fn block_insertion(block: &Block, text: &str, content: &str, newline: &str) -> Result<Replacement, MapError> {
    let close = block_close(text, block).ok_or_else(|| MapError::plain("MAP_SOURCE_BLOCK_UNCLOSED", "Cannot insert into an unclosed source block"))?;
    let indent = line_indent(text, close);
    Ok(Replacement::new(close, close, format!("\t{content}{newline}{indent}")))
}

pub fn assignments_of<'b, 'a>(block: &'b Block<'a>, key: &'b str) -> impl Iterator<Item = &'b Assignment<'a>> {
    block.assignments().filter(move |a| a.key.value == key)
}

pub fn block_value<'b, 'a>(assignment: &'b Assignment<'a>) -> Option<&'b Block<'a>> {
    match &assignment.value {
        Node::Block(b) => Some(b),
        Node::Scalar(_) => None,
    }
}

fn scalar_span(assignment: &Assignment) -> Option<(usize, usize)> {
    match &assignment.value {
        Node::Scalar(s) => Some((s.start as usize, s.end as usize)),
        Node::Block(_) => None,
    }
}

fn span(assignment: &Assignment) -> (usize, usize) {
    (assignment.key.start as usize, assignment.end() as usize)
}

/// Parses `source` and hands the first top-level `key` assignment (with a block value) to `f`.
pub fn with_top_block<R>(source: &ScriptSource, keys: &[&str], f: impl FnOnce(&Assignment, &Block) -> Result<R, MapError>) -> Result<R, MapError> {
    let document = reader::parse_clausewitz(&source.text, source.bytes.len(), false);
    let assignment = keys
        .iter()
        .find_map(|key| assignments_of(&document.root, key).next())
        .ok_or_else(|| MapError::plain("MAP_SOURCE_BLOCK_MISSING", format!("{} has no {} block", source.path, keys[0])))?;
    let block = block_value(assignment).ok_or_else(|| MapError::plain("MAP_SOURCE_BLOCK_MISSING", format!("{} has no {} block", source.path, keys[0])))?;
    f(assignment, block)
}

fn remove_assignments(block: &Block, key: &str, replacements: &mut Vec<Replacement>) {
    for assignment in assignments_of(block, key) {
        let (start, end) = span(assignment);
        replacements.push(Replacement::new(start, end, ""));
    }
}

/// `patchState`: the state file with the selected fields rewritten and every other byte kept.
pub fn patch_state(source: &ScriptSource, data: &StateData, fields: PatchFields, extra: &[Replacement]) -> Result<Vec<u8>, MapError> {
    let text = source.text.as_str();
    let newline = source.newline;
    let replacements = with_top_block(source, &["state"], |assignment, block| {
        let mut replacements: Vec<Replacement> = extra.to_vec();
        let mut insertions: Vec<String> = Vec::new();
        let state_indent = line_indent(text, assignment.key.start as usize);
        let scalar = |key: &str, value: String, replacements: &mut Vec<Replacement>, insertions: &mut Vec<String>| match assignments_of(block, key)
            .next()
            .and_then(scalar_span)
        {
            Some((start, end)) => replacements.push(Replacement::new(start, end, value)),
            None => insertions.push(format!("{key} = {value}")),
        };
        if fields.id {
            scalar("id", number_text(data.id as f64)?, &mut replacements, &mut insertions);
        }
        if fields.name {
            scalar("name", quote(&data.name), &mut replacements, &mut insertions);
        }
        if fields.manpower {
            scalar("manpower", number_text(data.manpower)?, &mut replacements, &mut insertions);
        }
        if fields.category {
            scalar("state_category", data.category.clone(), &mut replacements, &mut insertions);
        }
        if fields.resources {
            let rendered = format!("resources = {}", render_scalar_map(&data.resources, &format!("{state_indent}\t"), newline)?);
            match assignments_of(block, "resources").next() {
                Some(existing) => {
                    let (start, end) = span(existing);
                    replacements.push(Replacement::new(start, end, rendered));
                }
                None if !data.resources.is_empty() => insertions.push(rendered),
                None => {}
            }
        }
        if fields.provinces {
            let rendered = format!("provinces = {}", render_number_list(&data.provinces, &format!("{state_indent}\t"), newline));
            match assignments_of(block, "provinces").next() {
                Some(existing) => {
                    let (start, end) = span(existing);
                    replacements.push(Replacement::new(start, end, rendered));
                }
                None => insertions.push(rendered),
            }
        }
        let history_changed = fields.owner || fields.controller || fields.cores || fields.claims || fields.victory_points || fields.buildings;
        if history_changed {
            match block.child_blocks("history").next() {
                None => insertions.push(format!("history = {}", compile_history(data, &format!("{state_indent}\t"), newline)?)),
                Some(history) => {
                    let history_indent = line_indent(text, history.start as usize);
                    let mut history_insertions: Vec<String> = Vec::new();
                    let optional = |key: &str, value: Option<&String>, replacements: &mut Vec<Replacement>, history_insertions: &mut Vec<String>| {
                        let matching: Vec<&Assignment> = assignments_of(history, key).collect();
                        match value {
                            None => remove_assignments(history, key, replacements),
                            Some(value) => match matching.first().and_then(|a| scalar_span(a)) {
                                Some((start, end)) => {
                                    replacements.push(Replacement::new(start, end, value.clone()));
                                    for duplicate in &matching[1..] {
                                        let (start, end) = span(duplicate);
                                        replacements.push(Replacement::new(start, end, ""));
                                    }
                                }
                                None => {
                                    remove_assignments(history, key, replacements);
                                    history_insertions.push(format!("{key} = {value}"));
                                }
                            },
                        }
                    };
                    if fields.owner {
                        optional("owner", data.owner.as_ref(), &mut replacements, &mut history_insertions);
                    }
                    if fields.controller {
                        optional("controller", data.controller.as_ref(), &mut replacements, &mut history_insertions);
                    }
                    if fields.cores {
                        remove_assignments(history, "add_core_of", &mut replacements);
                        history_insertions.extend(unique_strings(&data.cores).into_iter().map(|tag| format!("add_core_of = {tag}")));
                    }
                    if fields.claims {
                        remove_assignments(history, "add_claim_by", &mut replacements);
                        history_insertions.extend(unique_strings(&data.claims).into_iter().map(|tag| format!("add_claim_by = {tag}")));
                    }
                    if fields.victory_points {
                        remove_assignments(history, "victory_points", &mut replacements);
                        for (province, value) in sorted_victory_points(&data.victory_points) {
                            history_insertions.push(format!("victory_points = {{ {province} {} }}", number_text(value)?));
                        }
                    }
                    if fields.buildings {
                        let rendered = format!("buildings = {}", render_buildings(data, &format!("{history_indent}\t"), newline)?);
                        match assignments_of(history, "buildings").next() {
                            Some(existing) => {
                                let (start, end) = span(existing);
                                replacements.push(Replacement::new(start, end, rendered));
                            }
                            None if !data.state_buildings.is_empty() || !data.province_buildings.is_empty() => history_insertions.push(rendered),
                            None => {}
                        }
                    }
                    if !history_insertions.is_empty() {
                        replacements.push(block_insertion(history, text, &history_insertions.join(&format!("{newline}{history_indent}\t")), newline)?);
                    }
                }
            }
        }
        if !insertions.is_empty() {
            replacements.push(block_insertion(block, text, &insertions.join(&format!("{newline}{state_indent}\t")), newline)?);
        }
        Ok(replacements)
    })?;
    source.apply(&replacements)
}

/// `patchRegion`.
pub fn patch_region(source: &ScriptSource, provinces: &[i64], id: Option<i64>, name: Option<&str>, patch_provinces: bool) -> Result<Vec<u8>, MapError> {
    let text = source.text.as_str();
    let newline = source.newline;
    let replacements = with_top_block(source, &["strategic_region", "strategic_region_template"], |assignment, block| {
        let mut replacements = Vec::new();
        let indent = line_indent(text, assignment.key.start as usize);
        if patch_provinces {
            let rendered = format!("provinces = {}", render_number_list(provinces, &format!("{indent}\t"), newline));
            match assignments_of(block, "provinces").next() {
                None => replacements.push(block_insertion(block, text, &rendered, newline)?),
                Some(existing) => {
                    let (start, end) = span(existing);
                    replacements.push(Replacement::new(start, end, rendered));
                }
            }
        }
        for (key, value) in [("id", id.map(|v| number_text(v as f64)).transpose()?), ("name", name.map(quote))] {
            let Some(value) = value else { continue };
            match assignments_of(block, key).next().and_then(scalar_span) {
                Some((start, end)) => replacements.push(Replacement::new(start, end, value)),
                None => replacements.push(block_insertion(block, text, &format!("{key} = {value}"), newline)?),
            }
        }
        Ok(replacements)
    })?;
    source.apply(&replacements)
}

/// `assertDatedStateHistorySafe`: refuses a patch of a field a dated history block also sets,
/// when that block applies at the earliest bookmark (or province membership moves).
pub fn assert_dated_history_safe(
    index: &MapIndex,
    state: &StateRecord,
    source: &ScriptSource,
    fields: PatchFields,
    operation_id: &str,
) -> Result<(), MapError> {
    let earliest = index.earliest_bookmark.as_ref();
    with_top_block(source, &["state"], |_, block| {
        let Some(history) = block.child_blocks("history").next() else { return Ok(()) };
        for entry in history.assignments() {
            let Some(dated) = block_value(entry) else { continue };
            let Some(dated_at) = parse_map_date(&entry.key.value) else { continue };
            let keys: Vec<&str> = dated.assignments().map(|a| a.key.value.as_ref()).collect();
            let has = |key: &str| keys.contains(&key);
            let applicable = earliest.is_none_or(|e| dated_at <= e.ordinal);
            let affected = [
                ("owner", fields.owner && has("owner") && applicable),
                ("controller", fields.controller && has("controller") && applicable),
                ("cores", fields.cores && (has("add_core_of") || has("remove_core_of")) && applicable),
                ("claims", fields.claims && (has("add_claim_by") || has("remove_claim_by")) && applicable),
                ("victoryPoints", ((fields.victory_points && applicable) || fields.provinces) && has("victory_points")),
                ("buildings", ((fields.buildings && applicable) || fields.provinces) && has("buildings")),
            ];
            if let Some((field, _)) = affected.iter().find(|(_, selected)| *selected) {
                return Err(MapError::new(
                    "MAP_DATED_STATE_HISTORY_CONFLICT",
                    format!("State {} has a dated {field} change that this map operation cannot safely rewrite", state.id),
                    json!({
                        "operationId": operation_id,
                        "stateId": state.id,
                        "field": field,
                        "datedAt": entry.key.value,
                        "earliestBookmark": earliest.map(|e| e.value.clone()),
                        "sourcePath": state.path,
                        "sourceOffset": utf16_offset(&source.text, entry.key.start as usize),
                    }),
                ));
            }
        }
        Ok(())
    })
    .or_else(|error| if error.code == "MAP_SOURCE_BLOCK_MISSING" { Ok(()) } else { Err(error) })
}

/// A byte offset of a decoded text as the TypeScript string offset (UTF-16 code units).
pub fn utf16_offset(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].encode_utf16().count()
}

/// `commitState`: patches the state's file into the plan, after the dated-history check.
#[allow(clippy::too_many_arguments)]
pub fn commit_state(
    index: &MapIndex,
    changes: &mut Changes,
    state: &StateRecord,
    data: &StateData,
    fields: PatchFields,
    operation_id: &str,
    dated_rewrite: Option<&[Replacement]>,
    dated_rewrite_follows_provinces: bool,
) -> Result<(), MapError> {
    let file = file_by_display(index, &state.path)?;
    let source = ScriptSource::of(file);
    let checked = if dated_rewrite_follows_provinces { PatchFields { provinces: false, victory_points: false, buildings: false, ..fields } } else { fields };
    assert_dated_history_safe(index, state, &source, checked, operation_id)?;
    let bytes = patch_state(&source, data, fields, dated_rewrite.unwrap_or(&[]))?;
    changes.add_text(&file.relative_path, bytes, operation_id);
    Ok(())
}

/// `commitRegion`.
pub fn commit_region(index: &MapIndex, changes: &mut Changes, region: &StrategicRegionRecord, provinces: &[i64], operation_id: &str) -> Result<(), MapError> {
    let file = file_by_display(index, &region.path)?;
    let source = ScriptSource::of(file);
    let bytes = patch_region(&source, provinces, None, None, true)?;
    changes.add_text(&file.relative_path, bytes, operation_id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> StateData {
        StateData {
            id: 7,
            name: "STATE_7".into(),
            manpower: 1500.5,
            category: "town".into(),
            provinces: vec![3, 1, 2, 3],
            resources: BTreeMap::from([("steel".into(), 4.0), ("oil".into(), 2.25)]),
            owner: Some("AAA".into()),
            cores: vec!["BBB".into(), "AAA".into(), "BBB".into()],
            victory_points: vec![(2, 5.0), (1, 10.0)],
            province_buildings: BTreeMap::from([(2, BTreeMap::from([("naval_base".into(), 1.0)]))]),
            state_buildings: BTreeMap::from([("infrastructure".into(), 3.0)]),
            ..StateData::default()
        }
    }

    #[test]
    fn compiles_a_new_state_like_the_typescript() {
        let text = String::from_utf8(compile_state(&data(), "\n").unwrap()).unwrap();
        let expected = "state = {\n\tid = 7\n\tname = \"STATE_7\"\n\tmanpower = 1500.5\n\tstate_category = town\n\tresources = {\n\t\toil = 2.25\n\t\tsteel = 4\n\t}\n\tprovinces = {\n\t\t1 2 3\n\t}\n\thistory = {\n\t\towner = AAA\n\t\tadd_core_of = AAA\n\t\tadd_core_of = BBB\n\t\tvictory_points = { 1 10 }\n\t\tvictory_points = { 2 5 }\n\t\tbuildings = {\n\t\t\tinfrastructure = 3\n\t\t\t2 = {\n\t\t\t\tnaval_base = 1\n\t\t\t}\n\t\t}\n\t}\n}\n";
        assert_eq!(text, expected);
    }

    #[test]
    fn patches_only_the_selected_fields_and_keeps_comments() {
        let source = ScriptSource::from_bytes(b"# keep\nstate = {\n\tid = 7 # id\n\tname = \"STATE_7\"\n\tmanpower = 10\n\tprovinces = { 1 2 }\n\thistory = {\n\t\towner = AAA\n\t\towner = CCC\n\t}\n}\n", "mod:history/states/7.txt");
        let mut wanted = data();
        wanted.provinces = vec![1, 2, 5];
        wanted.owner = Some("BBB".into());
        let out = patch_state(&source, &wanted, PatchFields { provinces: true, owner: true, cores: true, ..PatchFields::default() }, &[]).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "# keep\nstate = {\n\tid = 7 # id\n\tname = \"STATE_7\"\n\tmanpower = 10\n\tprovinces = {\n\t\t1 2 5\n\t}\n\thistory = {\n\t\towner = BBB\n\t\t\n\t\tadd_core_of = AAA\n\t\tadd_core_of = BBB\n\t}\n}\n"
        );
    }

    #[test]
    fn refuses_an_insertion_into_an_unclosed_block() {
        let source = ScriptSource::from_bytes(b"state = {\n\tid = 7\n", "mod:x.txt");
        let error = patch_state(&source, &data(), PatchFields { category: true, ..PatchFields::default() }, &[]).unwrap_err();
        assert_eq!(error.code, "MAP_SOURCE_BLOCK_UNCLOSED");
    }

    #[test]
    fn patches_a_region() {
        let source = ScriptSource::from_bytes(b"strategic_region = {\r\n\tid = 4\r\n\tprovinces = { 1 2 }\r\n}\r\n", "mod:map/strategicregions/4.txt");
        let out = patch_region(&source, &[2, 9], None, Some("R"), true).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "strategic_region = {\r\n\tid = 4\r\n\tprovinces = {\r\n\t\t2 9\r\n\t}\r\n\tname = \"R\"\r\n}\r\n");
    }
}
