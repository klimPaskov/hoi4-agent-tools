//! `merge_provinces` and `remove_province`, and the remap of the data files that name provinces.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`compactedProvinceIds`,
//! `applyMergeProvinces`, `remapStateProvinceData`, `remapReferenceFiles`,
//! `replaceWhitespaceData`, `uniqueConsecutive`, `stateMembershipId`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use super::split_state::contiguous;
use super::states::{region_membership_id, same_policy};
use super::{Op, int_list};
use crate::landmass::text::number_text;
use crate::model::{MapError, MapIndex, as_id};
use crate::parse::records::ProvinceDefinition;
use crate::parse::text::js_number;
use crate::write::changes::{Changes, current_index, file_by_display};
use crate::write::plan::{ChangedBounds, replace_delimited_fields};
use crate::write::source::TableSource;
use crate::write::state::{PatchFields, StateData, clone_state, commit_region, commit_state, unique_sorted};

/// Old province id to new one.
pub type ProvinceIds = BTreeMap<i64, i64>;

fn remap(ids: &ProvinceIds, province: i64) -> i64 {
    ids.get(&province).copied().unwrap_or(province)
}

fn remap_number(ids: &ProvinceIds, province: f64) -> f64 {
    as_id(province).and_then(|id| ids.get(&id)).map_or(province, |&id| id as f64)
}

/// `stateMembershipId`.
fn state_membership_id(index: &MapIndex, province: i64) -> Result<Option<i64>, MapError> {
    let states = index.states_of(province);
    if states.len() > 1 {
        return Err(MapError::plain("MAP_STATE_MEMBERSHIP_AMBIGUOUS", format!("Province {province} belongs to multiple states")));
    }
    Ok(states.first().map(|&at| index.states[at].id))
}

/// `compactedProvinceIds`: the ids after the sources are gone and the table closed up.
fn compacted_province_ids(index: &MapIndex, sources: &BTreeSet<i64>, target: i64) -> Result<ProvinceIds, MapError> {
    let ids: BTreeSet<i64> = index.definitions.iter().map(|d| d.id).collect();
    let duplicate_ids: Vec<i64> = index.duplicate_ids.iter().filter(|(_, list)| list.len() > 1).map(|(id, _)| *id).collect();
    let duplicate_colors: Vec<String> = index.duplicate_colors.iter().filter(|(_, list)| list.len() > 1).map(|(color, _)| color.clone()).collect();
    if !duplicate_ids.is_empty() || !duplicate_colors.is_empty() {
        return Err(MapError::new(
            "MAP_PROVINCE_ID_RENUMBER_AMBIGUOUS",
            "Province IDs cannot be compacted while the active definition table has duplicate IDs or colors",
            json!({ "duplicateIds": duplicate_ids, "duplicateColors": duplicate_colors }),
        ));
    }
    if !contiguous(&ids, 0) {
        return Err(MapError::new(
            "MAP_PROVINCE_ID_GAP",
            "Province IDs must be contiguous from zero before a merge can compact them safely",
            json!({ "ids": ids }),
        ));
    }
    let mut result: ProvinceIds = ids.iter().filter(|id| !sources.contains(id)).zip(0..).map(|(&id, next)| (id, next)).collect();
    let Some(&remapped) = result.get(&target) else {
        return Err(MapError::new("MAP_PROVINCE_ID_RENUMBER_AMBIGUOUS", "Province merge target did not survive ID compaction", json!({ "target": target })));
    };
    for &source in sources {
        result.insert(source, remapped);
    }
    Ok(result)
}

/// `remapStateProvinceData`.
pub(super) fn remap_state_data(data: &mut StateData, ids: &ProvinceIds) -> PatchFields {
    let mut fields = PatchFields::default();
    if data.provinces.iter().any(|&id| remap(ids, id) != id) {
        let mapped: Vec<i64> = data.provinces.iter().map(|&id| remap(ids, id)).collect();
        data.provinces = unique_sorted(&mapped);
        fields.provinces = true;
    }
    if data.victory_points.iter().any(|point| remap(ids, point.0) != point.0) {
        let mut totals: Vec<(i64, f64)> = Vec::new();
        for &(province, value) in &data.victory_points {
            let province = remap(ids, province);
            match totals.iter_mut().find(|total| total.0 == province) {
                Some(total) => total.1 += value,
                None => totals.push((province, value)),
            }
        }
        data.victory_points = totals;
        fields.victory_points = true;
    }
    if data.province_buildings.keys().any(|&id| remap(ids, id) != id) {
        let mut totals: BTreeMap<i64, BTreeMap<String, f64>> = BTreeMap::new();
        for (&province, buildings) in &data.province_buildings {
            let total = totals.entry(remap(ids, province)).or_default();
            for (name, level) in buildings {
                *total.entry(name.clone()).or_insert(0.0) += level;
            }
        }
        data.province_buildings = totals;
        fields.buildings = true;
    }
    fields
}

/// `replaceWhitespaceData`: the data of a row replaced, its indent and comment kept.
fn replace_whitespace_data(line: &str, value: &str) -> String {
    let (data, comment) = line.find('#').map_or((line, ""), |at| line.split_at(at));
    let leading = &data[..data.len() - data.trim_start().len()];
    let trailing = &data[data.trim_end().len()..];
    format!("{leading}{value}{trailing}{comment}")
}

fn unique_consecutive(values: impl IntoIterator<Item = i64>) -> Vec<i64> {
    let mut result: Vec<i64> = Vec::new();
    for value in values {
        if result.last() != Some(&value) {
            result.push(value);
        }
    }
    result
}

/// The row edits of one data file.
struct Rows {
    table: TableSource,
    replacements: Vec<(usize, usize, String)>,
}

impl Rows {
    fn of(index: &MapIndex, document: usize) -> Result<Rows, MapError> {
        let table = TableSource::of(file_by_display(index, &index.documents[document].path)?)?;
        Ok(Rows { table, replacements: Vec::new() })
    }

    /// Removes the row of one-based line `line`.
    fn remove(&mut self, line: usize) {
        if let Some(row) = line.checked_sub(1).and_then(|at| self.table.document.lines.get(at)) {
            self.replacements.push((row.start, row.full_end, String::new()));
        }
    }

    /// Replaces the text of one-based line `line` with what `edit` makes of it.
    fn edit(&mut self, line: usize, edit: impl FnOnce(&str) -> Result<String, MapError>) -> Result<(), MapError> {
        let Some(at) = line.checked_sub(1) else { return Ok(()) };
        if let (Some(row), Some(text)) = (self.table.document.lines.get(at), self.table.line(at)) {
            let replaced = edit(&text)?;
            self.replacements.push((row.start, row.end, replaced));
        }
        Ok(())
    }

    fn commit(self, changes: &mut Changes, operation_id: &str) -> Result<(), MapError> {
        if !self.replacements.is_empty() {
            changes.add_text(&self.table.relative_path, self.table.apply(&self.replacements)?, operation_id);
        }
        Ok(())
    }
}

fn fields_of(list: Vec<(usize, String)>) -> BTreeMap<usize, String> {
    list.into_iter().collect()
}

/// `remapReferenceFiles`: adjacencies, supply nodes, railways and positions that name a province.
pub fn remap_reference_files(index: &MapIndex, changes: &mut Changes, ids: &ProvinceIds, operation_id: &str) -> Result<(), MapError> {
    if let Some(first) = index.adjacencies.first() {
        let mut rows = Rows::of(index, first.document)?;
        let mapped: Vec<(f64, f64, f64, String, bool)> = index
            .adjacencies
            .iter()
            .map(|a| {
                let (from, to, through) = (remap_number(ids, a.from), remap_number(ids, a.to), remap_number(ids, a.through));
                let key = format!("{}:{}:{}:{}", js_number(from.min(to)), js_number(from.max(to)), a.kind, js_number(through));
                (from, to, through, key, from != a.from || to != a.to || through != a.through)
            })
            .collect();
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for (at, entry) in mapped.iter().enumerate() {
            match groups.iter_mut().find(|group| group.0 == entry.3) {
                Some(group) => group.1.push(at),
                None => groups.push((&entry.3, vec![at])),
            }
        }
        for (_, group) in &groups {
            if !group.iter().any(|&at| mapped[at].4) {
                continue;
            }
            let keep = group.iter().copied().find(|&at| !mapped[at].4).unwrap_or(group[0]);
            for &at in group {
                let record = &index.adjacencies[at];
                let (from, to, through, _, affected) = &mapped[at];
                if from == to || at != keep {
                    rows.remove(record.line);
                } else if *affected {
                    let mut fields = Vec::new();
                    for (field, new, old) in [(0, *from, record.from), (1, *to, record.to), (3, *through, record.through)] {
                        if new != old {
                            fields.push((field, js_number(new)));
                        }
                    }
                    rows.edit(record.line, |text| replace_delimited_fields(text, &fields_of(fields)))?;
                }
            }
        }
        rows.commit(changes, operation_id)?;
    }
    if let Some(first) = index.supply_nodes.first() {
        let mut rows = Rows::of(index, first.document)?;
        let mut groups: Vec<(i64, Vec<usize>)> = Vec::new();
        for (at, node) in index.supply_nodes.iter().enumerate() {
            let province = remap(ids, node.province_id);
            match groups.iter_mut().find(|group| group.0 == province) {
                Some(group) => group.1.push(at),
                None => groups.push((province, vec![at])),
            }
        }
        for (province, group) in &groups {
            let affected = |at: usize| index.supply_nodes[at].province_id != *province;
            if !group.iter().any(|&at| affected(at)) {
                continue;
            }
            let keep = group.iter().copied().find(|&at| !affected(at)).unwrap_or(group[0]);
            let level = group.iter().map(|&at| index.supply_nodes[at].level).max().unwrap_or(0);
            for &at in group {
                let line = index.supply_nodes[at].line;
                if at == keep {
                    rows.edit(line, |text| Ok(replace_whitespace_data(text, &format!("{level} {province}"))))?;
                } else {
                    rows.remove(line);
                }
            }
        }
        rows.commit(changes, operation_id)?;
    }
    if let Some(first) = index.railways.first() {
        let mut rows = Rows::of(index, first.document)?;
        for railway in &index.railways {
            let provinces = unique_consecutive(railway.provinces.iter().map(|&id| remap(ids, id)));
            if provinces == railway.provinces {
                continue;
            }
            if provinces.len() < 2 {
                rows.remove(railway.line);
                continue;
            }
            let list: Vec<String> = provinces.iter().map(i64::to_string).collect();
            let value = format!("{} {} {}", railway.level, provinces.len(), list.join(" "));
            rows.edit(railway.line, |text| Ok(replace_whitespace_data(text, &value)))?;
        }
        rows.commit(changes, operation_id)?;
    }
    let documents: BTreeSet<usize> = index.unit_positions.iter().map(|record| record.document).collect();
    for document in documents {
        let mut rows = Rows::of(index, document)?;
        for record in index.unit_positions.iter().filter(|record| record.document == document) {
            let province = remap_number(ids, record.province_id);
            if province != record.province_id {
                let value = number_text(province)?;
                rows.edit(record.line, |text| replace_delimited_fields(text, &fields_of(vec![(0, value)])))?;
            }
        }
        rows.commit(changes, operation_id)?;
    }
    if let Some(first) = index.building_positions.first() {
        let mut rows = Rows::of(index, first.document)?;
        for record in &index.building_positions {
            let sea = remap_number(ids, record.adjacent_sea_province);
            if sea != record.adjacent_sea_province {
                let value = number_text(sea)?;
                rows.edit(record.line, |text| replace_delimited_fields(text, &fields_of(vec![(6, value)])))?;
            }
        }
        rows.commit(changes, operation_id)?;
    }
    Ok(())
}

/// `applyMergeProvinces`, for `merge_provinces` and `remove_province`.
pub fn apply_merge_provinces(base: &MapIndex, changes: &mut Changes, op: &Op) -> Result<Option<ChangedBounds>, MapError> {
    let policy = [
        ("membership", "require-same"),
        ("victoryPoints", "sum-into-target"),
        ("provinceBuildings", "sum-into-target"),
        ("references", "remap-to-target-and-deduplicate"),
    ];
    if !same_policy(op.raw.get("distribution"), &policy) {
        return Err(MapError::plain(
            "MAP_PROVINCE_DISTRIBUTION_REQUIRED",
            "Province merge requires complete explicit membership, data, and reference policies",
        ));
    }
    let index = current_index(base, changes)?;
    let removing = op.kind == "remove_province";
    let source_ids =
        if removing { int_list(op.raw.get("provinceId").map(|id| json!([id])).as_ref()) } else { unique_sorted(&int_list(op.raw.get("sourceProvinceIds"))) };
    let target_id = op.raw[if removing { "mergeIntoProvinceId" } else { "targetProvinceId" }].as_i64().unwrap_or(-1);
    let sources: Vec<i64> = source_ids.into_iter().filter(|&id| id != target_id).collect();
    let selection = || MapError::plain("MAP_PROVINCE_SELECTION_INVALID", "Merge target and source provinces must exist and differ");
    let target = index.definition(target_id).ok_or_else(selection)?;
    if sources.is_empty() {
        return Err(selection());
    }
    let mut definitions: Vec<&ProvinceDefinition> = vec![target];
    for &id in &sources {
        definitions.push(index.definition(id).ok_or_else(selection)?);
    }
    let source_set: BTreeSet<i64> = sources.iter().copied().collect();
    let ids = compacted_province_ids(&index, &source_set, target_id)?;
    if definitions.iter().any(|d| d.kind != target.kind) {
        return Err(MapError::plain("MAP_PROVINCE_TYPE_MISMATCH", "Merged provinces must have the same type"));
    }
    let mut state_ids = BTreeSet::new();
    let mut region_ids = BTreeSet::new();
    for definition in &definitions {
        state_ids.insert(state_membership_id(&index, definition.id)?.unwrap_or(-1));
    }
    for definition in &definitions {
        region_ids.insert(region_membership_id(&index, definition.id)?);
    }
    if state_ids.len() != 1 || region_ids.len() != 1 {
        return Err(MapError::plain("MAP_PROVINCE_MEMBERSHIP_MISMATCH", "Merged provinces must share state and strategic-region membership"));
    }
    let missing = || MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Province merge requires a 24-bit province bitmap");
    let bitmap = index.province_bitmap.as_ref().filter(|b| b.bits_per_pixel == 24 && index.raster.is_some()).ok_or_else(missing)?;
    let offsets = super::provinces::province_pixel_offsets(&index, &source_set, "Province merge recolor")?;
    let color = target.color;
    let next = bitmap.with_rgb_changes(offsets.into_iter().map(|offset| (offset, color)))?;
    let file =
        index.province_bitmap_file.map(|at| index.file(at)).ok_or_else(|| MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Province bitmap file is missing"))?;
    changes.add(&file.relative_path, Some(next.encode()?), &op.id, "image/bmp");

    let merged_coastal = definitions.iter().any(|d| d.coastal);
    let mut updates: BTreeMap<i64, ProvinceDefinition> = BTreeMap::new();
    for definition in &index.definitions {
        if source_set.contains(&definition.id) {
            continue;
        }
        let new_id = remap(&ids, definition.id);
        let coastal = if definition.id == target_id { merged_coastal } else { definition.coastal };
        if new_id != definition.id || coastal != definition.coastal {
            let mut updated = definition.clone();
            updated.id = new_id;
            updated.coastal = coastal;
            updates.insert(definition.id, updated);
        }
    }
    let (path, bytes) = super::provinces::patch_definitions(&index, &updates, &source_set)?;
    changes.add_text(&path, bytes, &op.id);
    for state in &index.states {
        let mut data = clone_state(state);
        let fields = remap_state_data(&mut data, &ids);
        if fields.provinces || fields.victory_points || fields.buildings {
            commit_state(&index, changes, state, &data, fields, &op.id, None, false)?;
        }
    }
    for region in &index.regions {
        if region.provinces.iter().all(|&id| remap(&ids, id) == id) {
            continue;
        }
        let mapped: Vec<i64> = region.provinces.iter().map(|&id| remap(&ids, id)).collect();
        commit_region(&index, changes, region, &unique_sorted(&mapped), &op.id)?;
    }
    remap_reference_files(&index, changes, &ids, &op.id)?;
    let bounds = bitmap.diff_bounds(&next)?.ok_or_else(|| MapError::plain("MAP_PROVINCE_MERGE_NO_CHANGE", "Province merge did not change any bitmap pixel"))?;
    let [min_x, min_y, max_x, max_y, count] = bounds;
    Ok(Some(ChangedBounds { min_x: i64::from(min_x), min_y: i64::from(min_y), max_x: i64::from(max_x), max_y: i64::from(max_y), count: u64::from(count) }))
}
