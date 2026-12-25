//! `split_state` and `create_state`: a new state from provinces of an existing one.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`requireSplitPolicy`, `splitScalar`,
//! `splitMap`, `splitTag`, `splitTags`, `allocateStateId`, `rootEvidence`, `contiguous`,
//! `maximumObservedId`, `distributeDatedHistory`, `applySplitState`), and the
//! `statesAcrossRoots` list of `MapWorkspaceIndex` in `map/model.ts`, commit `b55a8aad`.

use std::collections::{BTreeMap, BTreeSet};

use hoi4_core::canonical::compare_code_units;
use hoi4_core::files::ScannedFile;
use serde_json::{Value, json};

use super::localisation::{apply_english_policy, entries_of};
use super::states::{js_round, province_pixel_total, remap_building_position_states, split_map_proportional, split_scalar_proportional, state_by_id};
use super::{Op, field_str, int_list, not_ported};
use crate::model::{MapError, MapIndex, normalized_path, root_kind_name};
use crate::parse::records;
use crate::parse::script::with_script;
use crate::parse::text::parse_map_date;
use crate::write::changes::{Changes, file_by_display, normalize_relative};
use crate::write::source::{Replacement, ScriptSource, line_indent};
use crate::write::state::{
    PatchFields, block_value, clone_state, commit_state, compile_state, is_level_state_building, unique_sorted, unique_strings, with_top_block,
};

fn in_roots(relative: &str, roots: &[String]) -> bool {
    let value = normalized_path(relative);
    roots.iter().any(|root| value == *root || value.starts_with(&format!("{root}/")))
}

/// `statesAcrossRoots`: the id and file of every state file in every root, shadowed ones too.
pub fn states_across_roots(index: &MapIndex) -> Vec<(i64, &ScannedFile)> {
    let earliest = index.earliest_bookmark.clone();
    index
        .files
        .iter()
        .filter(|f| in_roots(&f.relative_path, &index.roots.states))
        .filter_map(|f| {
            let mut sink = Vec::new();
            with_script(&f.bytes, &f.display_path, |s| records::parse_state(s, &mut sink, earliest.as_ref())).map(|state| (state.id, f))
        })
        .collect()
}

/// `rootEvidence`.
pub fn root_evidence(records: &[(i64, &ScannedFile)]) -> Vec<Value> {
    struct Group {
        root_kind: &'static str,
        load_order: u32,
        paths: BTreeSet<String>,
        sample: String,
        maximum: i64,
    }
    let mut groups: Vec<Group> = Vec::new();
    for (id, file) in records {
        let kind = root_kind_name(file.root_kind);
        match groups.iter_mut().find(|g| g.root_kind == kind && g.load_order == file.load_order) {
            None => groups.push(Group {
                root_kind: kind,
                load_order: file.load_order,
                paths: BTreeSet::from([file.display_path.clone()]),
                sample: file.display_path.clone(),
                maximum: *id,
            }),
            Some(group) => {
                group.paths.insert(file.display_path.clone());
                if compare_code_units(&file.display_path, &group.sample).is_lt() {
                    group.sample = file.display_path.clone();
                }
                group.maximum = group.maximum.max(*id);
            }
        }
    }
    groups.sort_by(|a, b| a.load_order.cmp(&b.load_order).then(compare_code_units(a.root_kind, b.root_kind)));
    groups
        .into_iter()
        .map(|g| json!({ "rootKind": g.root_kind, "loadOrder": g.load_order, "samplePath": g.sample, "maximumId": g.maximum, "sourceCount": g.paths.len() }))
        .collect()
}

/// `contiguous`.
pub fn contiguous(ids: &BTreeSet<i64>, start: i64) -> bool {
    for (expected, &id) in (start..).zip(ids.iter()) {
        if id != expected {
            return false;
        }
    }
    true
}

/// `allocateStateId`: the requested id when it is free in every root, else the lowest free one.
pub fn allocate_state_id(index: &MapIndex, requested: Option<f64>) -> Result<(i64, Value), MapError> {
    let across = states_across_roots(index);
    let highest = across.iter().map(|(id, _)| *id).max().unwrap_or(0).max(0);
    let used: BTreeSet<i64> = across.iter().map(|(id, _)| *id).collect();
    if let Some(requested) = requested {
        if requested.fract() != 0.0 || requested <= 0.0 || requested > 2_147_483_647.0 {
            return Err(MapError::plain("MAP_STATE_ID_INVALID", "Explicit state ID must be a positive integer"));
        }
        let requested = requested as i64;
        if used.contains(&requested) {
            let code = if index.has_state(requested) { "MAP_STATE_ID_COLLISION" } else { "MAP_DEPENDENCY_STATE_ID_CONFLICT" };
            let mut sources: Vec<String> = across.iter().filter(|(id, _)| *id == requested).map(|(_, f)| f.display_path.clone()).collect();
            sources.sort();
            return Err(MapError::new(
                code,
                format!("Explicit state ID {requested} is already present in a scanned root"),
                json!({ "stateId": requested, "sources": sources }),
            ));
        }
        return Ok((
            requested,
            json!({
                "kind": "state-id", "allocated": requested, "strategy": "explicit-request-after-full-scan",
                "highestObserved": highest, "probes": used.len(), "roots": root_evidence(&across),
            }),
        ));
    }
    if highest >= 2_147_483_647 {
        return Err(MapError::plain("MAP_STATE_ID_EXHAUSTED", "No safe state ID remains available"));
    }
    let mut id = 1;
    let mut probes = 1;
    while used.contains(&id) {
        id += 1;
        probes += 1;
    }
    Ok((
        id,
        json!({
            "kind": "state-id", "allocated": id, "strategy": "lowest-positive-unused-active-id-across-roots",
            "highestObserved": highest, "contiguousBefore": contiguous(&used, 1), "probes": probes, "roots": root_evidence(&across),
        }),
    ))
}

/// The policy of one value of a split.
enum Split<'a> {
    Retain,
    Proportional,
    Exact(&'a Value),
}

fn split_of(value: &Value) -> Split<'_> {
    match value.get("method").and_then(Value::as_str) {
        Some("retain-in-source") => Split::Retain,
        Some("proportional-by-land-pixels") => Split::Proportional,
        _ => Split::Exact(value),
    }
}

/// `splitScalar`.
fn split_scalar(total: f64, ratio: f64, policy: &Value) -> Result<(f64, f64), MapError> {
    match split_of(policy) {
        Split::Retain => Ok((total, 0.0)),
        Split::Proportional => Ok(split_scalar_proportional(total, ratio)),
        Split::Exact(policy) => {
            let source = policy.get("source").and_then(Value::as_f64).unwrap_or(f64::NAN);
            let destination = policy.get("destination").and_then(Value::as_f64).unwrap_or(f64::NAN);
            if (source + destination - total).abs() > 0.000_001 {
                return Err(MapError::new(
                    "MAP_DISTRIBUTION_TOTAL_MISMATCH",
                    "Exact scalar distribution does not preserve the source total",
                    json!({ "total": total, "source": source, "destination": destination }),
                ));
            }
            Ok((source, destination))
        }
    }
}

fn number_map(value: Option<&Value>) -> BTreeMap<String, f64> {
    value.and_then(Value::as_object).map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_f64().unwrap_or(f64::NAN))).collect()).unwrap_or_default()
}

/// What stays with the source and what goes to the destination.
type SplitMaps = (BTreeMap<String, f64>, BTreeMap<String, f64>);

/// `splitMap`.
fn split_map(total: &BTreeMap<String, f64>, ratio: f64, policy: &Value, is_level: impl Fn(&str) -> bool) -> Result<SplitMaps, MapError> {
    match split_of(policy) {
        Split::Retain => Ok((total.clone(), BTreeMap::new())),
        Split::Proportional => Ok(split_map_proportional(total, ratio, is_level)),
        Split::Exact(policy) => {
            let source = number_map(policy.get("source"));
            let destination = number_map(policy.get("destination"));
            let keys: BTreeSet<&String> = total.keys().chain(source.keys()).chain(destination.keys()).collect();
            for key in keys {
                let sum = source.get(key).copied().unwrap_or(0.0) + destination.get(key).copied().unwrap_or(0.0);
                if (sum - total.get(key).copied().unwrap_or(0.0)).abs() > 0.000_001 {
                    return Err(MapError::plain("MAP_DISTRIBUTION_TOTAL_MISMATCH", format!("Exact map distribution does not preserve {key}")));
                }
            }
            Ok((source, destination))
        }
    }
}

/// `splitTag`.
fn split_tag(value: &Option<String>, policy: &Value) -> (Option<String>, Option<String>) {
    if policy.get("method").and_then(Value::as_str) == Some("copy-source") {
        return (value.clone(), value.clone());
    }
    (policy.get("source").and_then(Value::as_str).map(str::to_string), policy.get("destination").and_then(Value::as_str).map(str::to_string))
}

/// `splitTags`.
fn split_tags(value: &[String], policy: &Value) -> (Vec<String>, Vec<String>) {
    if policy.get("method").and_then(Value::as_str) == Some("copy-source") {
        return (value.to_vec(), value.to_vec());
    }
    let list = |key: &str| -> Vec<String> {
        policy.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
    };
    (unique_strings(&list("source")), unique_strings(&list("destination")))
}

/// `requireSplitPolicy`: the policy object, or the default of `create_state`.
fn require_split_policy(op: &Op) -> Result<Value, MapError> {
    let requested = op.raw.get("distribution");
    let automatic = requested.is_none() || requested.and_then(Value::as_str) == Some("proportional");
    if op.kind == "create_state" && automatic {
        let proportional = json!({ "method": "proportional-by-land-pixels" });
        let copy = json!({ "method": "copy-source" });
        return Ok(json!({
            "manpower": proportional, "resources": proportional, "stateBuildings": proportional,
            "owner": copy, "controller": copy, "cores": copy, "claims": copy,
            "victoryPoints": "follow-province", "provinceBuildings": "follow-province", "ports": "follow-province",
            "supplyNodes": "follow-province", "railways": "follow-province", "positions": "follow-province",
        }));
    }
    let complete = requested.and_then(Value::as_object).is_some_and(|policy| {
        ["manpower", "resources", "stateBuildings", "owner", "controller", "cores", "claims"].iter().all(|k| policy.get(*k).is_some_and(|v| !v.is_null()))
            && ["victoryPoints", "provinceBuildings", "ports", "supplyNodes", "railways", "positions"]
                .iter()
                .all(|k| policy.get(*k).and_then(Value::as_str) == Some("follow-province"))
    });
    if !complete {
        return Err(MapError::plain(
            "MAP_STATE_DISTRIBUTION_REQUIRED",
            "State creation requires a complete explicit value, ownership, port, network, position, and province-data distribution policy",
        ));
    }
    Ok(requested.cloned().unwrap_or(Value::Null))
}

/// `distributeDatedHistory`: the source's dated blocks split between the part it keeps (as
/// replacements of its own file) and the new state (as block text).
fn distribute_dated_history(index: &MapIndex, source: &ScriptSource, moved: &BTreeSet<i64>, ratio: f64) -> Result<(Vec<Replacement>, Vec<String>), MapError> {
    let text = source.text.as_str();
    let newline = source.newline;
    let slice = |start: u32, end: u32| text[start as usize..end as usize].to_string();
    with_top_block(source, &["state"], |_, block| {
        let mut kept: Vec<Replacement> = Vec::new();
        let mut destination: Vec<String> = Vec::new();
        let Some(history) = block.child_blocks("history").next() else { return Ok((kept, destination)) };
        for entry in history.assignments() {
            let Some(dated) = block_value(entry) else { continue };
            if parse_map_date(&entry.key.value).is_none() {
                continue;
            }
            let province_bound = dated.assignments().any(|c| c.key.value == "victory_points" || c.key.value == "buildings");
            if !province_bound {
                destination.push(slice(entry.key.start, entry.end()));
                continue;
            }
            let part = |keep: &dyn Fn(f64) -> bool, to_destination: bool, indent: &str| -> Option<String> {
                let mut rows: Vec<String> = Vec::new();
                for child in &dated.entries {
                    use hoi4_engine::symbol_index::reader::Entry;
                    let (start, end) = match child {
                        Entry::Scalar(s) => (s.start, s.end),
                        Entry::Assignment(a) => (a.key.start, a.end()),
                        Entry::Block(b) => (b.start, b.end),
                    };
                    if let Entry::Assignment(a) = child {
                        if a.key.value == "victory_points"
                            && let Some(points) = block_value(a)
                        {
                            if let Some(Entry::Scalar(first)) = points.entries.first()
                                && !keep(first.value.parse::<f64>().unwrap_or(f64::NAN))
                            {
                                continue;
                            }
                            rows.push(slice(start, end));
                            continue;
                        }
                        if a.key.value == "buildings"
                            && let Some(buildings) = block_value(a)
                        {
                            let mut inner: Vec<String> = Vec::new();
                            for building in &buildings.entries {
                                if let Entry::Assignment(b) = building {
                                    if !b.key.value.is_empty() && b.key.value.bytes().all(|c| c.is_ascii_digit()) {
                                        if keep(b.key.value.parse::<f64>().unwrap_or(f64::NAN)) {
                                            inner.push(slice(b.key.start, b.end()));
                                        }
                                        continue;
                                    }
                                    if let hoi4_engine::symbol_index::reader::Value::Scalar(level) = &b.value
                                        && is_decimal(&level.value)
                                    {
                                        let value: f64 = level.value.parse().unwrap_or(0.0);
                                        if is_level_state_building(index, &b.key.value) {
                                            inner.push(format!("{} = {}", b.key.value, level.value));
                                            continue;
                                        }
                                        let share = js_round(value * ratio);
                                        let kept = if to_destination { share } else { value - share };
                                        if kept > 0.0 {
                                            inner.push(format!("{} = {}", b.key.value, crate::parse::text::js_number(kept)));
                                        }
                                        continue;
                                    }
                                }
                                let (s, e) = match building {
                                    Entry::Scalar(s) => (s.start, s.end),
                                    Entry::Assignment(a) => (a.key.start, a.end()),
                                    Entry::Block(b) => (b.start, b.end),
                                };
                                inner.push(slice(s, e));
                            }
                            if !inner.is_empty() {
                                let rows_text: Vec<String> = inner.iter().map(|row| format!("{indent}\t\t{row}")).collect();
                                rows.push(format!("buildings = {{{newline}{}{newline}{indent}\t}}", rows_text.join(newline)));
                            }
                            continue;
                        }
                    }
                    rows.push(slice(start, end));
                }
                if rows.is_empty() {
                    return None;
                }
                let rows_text: Vec<String> = rows.iter().map(|row| format!("{indent}\t{row}")).collect();
                Some(format!("{} = {{{newline}{}{newline}{indent}}}", entry.key.value, rows_text.join(newline)))
            };
            let indent = line_indent(text, entry.key.start as usize);
            let keep_source = |id: f64| !(id.fract() == 0.0 && moved.contains(&(id as i64)));
            let keep_destination = |id: f64| id.fract() == 0.0 && moved.contains(&(id as i64));
            let source_text = part(&keep_source, false, &indent);
            kept.push(Replacement::new(entry.key.start as usize, entry.end() as usize, source_text.unwrap_or_default()));
            if let Some(text) = part(&keep_destination, true, "\t\t") {
                destination.push(text);
            }
        }
        Ok((kept, destination))
    })
}

/// `/^\d+(?:\.\d+)?$/`.
fn is_decimal(value: &str) -> bool {
    let (whole, fraction) = match value.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (value, None),
    };
    !whole.is_empty() && whole.bytes().all(|b| b.is_ascii_digit()) && fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

/// `/^[-A-Za-z0-9_.]+\.txt$/`.
fn safe_state_file_name(name: &str) -> bool {
    name.len() > 4 && name.ends_with(".txt") && name[..name.len() - 4].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// `applySplitState`.
pub fn apply_split_state(index: &MapIndex, changes: &mut Changes, allocations: &mut Vec<Value>, op: &Op) -> Result<(), MapError> {
    if op.raw.get("remapReferences").is_some() {
        return Err(not_ported(&format!("{}.remapReferences", op.kind)));
    }
    let policy = require_split_policy(op)?;
    let selected = unique_sorted(&int_list(op.raw.get("provinceIds")));
    let mut inferred: Vec<i64> = selected.iter().flat_map(|&p| index.states_of(p).iter().map(|&i| index.states[i].id)).collect();
    inferred.sort_unstable();
    inferred.dedup();
    let source_id = match op.raw.get("sourceStateId").and_then(Value::as_f64) {
        Some(id) => Some(id as i64),
        None if inferred.len() == 1 => Some(inferred[0]),
        None => None,
    };
    let Some(source_id) = source_id else {
        return Err(MapError::new(
            "MAP_STATE_SOURCE_AMBIGUOUS",
            "Source state could not be inferred because the selected provinces do not all belong to one state",
            json!({ "provinceIds": selected, "candidateStateIds": inferred }),
        ));
    };
    let source = state_by_id(index, source_id).ok_or_else(|| MapError::plain("MAP_STATE_NOT_FOUND", format!("State {source_id} does not exist")))?;
    let selected_set: BTreeSet<i64> = selected.iter().copied().collect();
    if selected.is_empty() || selected.iter().any(|id| !source.provinces.contains(id)) {
        return Err(MapError::plain("MAP_STATE_PROVINCE_SELECTION_INVALID", "Every new-state province must belong to the source state"));
    }
    if selected.len() == source.provinces.len() {
        return Err(MapError::plain("MAP_STATE_WOULD_BE_EMPTY", "A split must leave provinces in the source state"));
    }
    let (new_id, evidence) = allocate_state_id(index, op.raw.get("stateId").and_then(Value::as_f64))?;
    allocations.push(evidence);
    let source_pixels = province_pixel_total(index, &source.provinces);
    let destination_pixels = province_pixel_total(index, &selected);
    if source_pixels <= 0.0 || destination_pixels <= 0.0 {
        return Err(MapError::plain("MAP_STATE_DISTRIBUTION_GEOMETRY_MISSING", "Proportional state distribution requires province geometry"));
    }
    let ratio = destination_pixels / source_pixels;
    let mut source_data = clone_state(source);
    let mut destination = clone_state(source);
    destination.id = new_id;
    let requested_key = field_str(&op.raw, "name").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let display_name = field_str(&op.raw, "displayName").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if requested_key.is_none() && display_name.is_none() {
        return Err(MapError::plain("MAP_STATE_NAME_REQUIRED", "State creation requires name or displayName"));
    }
    destination.name = requested_key.unwrap_or_else(|| format!("STATE_{new_id}"));
    let localisation = match (&display_name, op.raw.get("localisation")) {
        (Some(display), None) => {
            let mut policy = json!({ "method": "upsert", "language": "l_english", "value": display });
            if entries_of(index, "l_english", &destination.name).is_empty() {
                let root = index.roots.localisation.first().map_or("localisation", String::as_str);
                policy["file"] = json!(format!("{root}/english/hoi4_agent_map_l_english.yml"));
            }
            Some(policy)
        }
        (_, given) => given.cloned(),
    };
    apply_english_policy(index, changes, &op.id, localisation.as_ref(), &destination.name)?;
    source_data.provinces.retain(|id| !selected_set.contains(id));
    destination.provinces = selected.clone();
    let get = |key: &str| policy.get(key).cloned().unwrap_or(Value::Null);
    (source_data.manpower, destination.manpower) = split_scalar(source.manpower, ratio, &get("manpower"))?;
    let resources = clone_state(source).resources;
    (source_data.resources, destination.resources) = split_map(&resources, ratio, &get("resources"), |_| false)?;
    let buildings = clone_state(source).state_buildings;
    (source_data.state_buildings, destination.state_buildings) = split_map(&buildings, ratio, &get("stateBuildings"), |b| is_level_state_building(index, b))?;
    (source_data.owner, destination.owner) = split_tag(&source.owner, &get("owner"));
    (source_data.controller, destination.controller) = split_tag(&source.controller, &get("controller"));
    (source_data.cores, destination.cores) = split_tags(&source.cores, &get("cores"));
    (source_data.claims, destination.claims) = split_tags(&source.claims, &get("claims"));
    source_data.victory_points.retain(|(p, _)| !selected_set.contains(p));
    destination.victory_points.retain(|(p, _)| selected_set.contains(p));
    source_data.province_buildings.retain(|p, _| !selected_set.contains(p));
    destination.province_buildings.retain(|p, _| selected_set.contains(p));
    let file = file_by_display(index, &source.path)?;
    let script = ScriptSource::of(file);
    let (kept, dated) = distribute_dated_history(index, &script, &selected_set, ratio)?;
    destination.dated_history = dated;
    let copy = |key: &str| policy.get(key).and_then(|p| p.get("method")).and_then(Value::as_str) == Some("copy-source");
    let fields = PatchFields {
        manpower: true,
        resources: true,
        provinces: true,
        owner: !copy("owner"),
        controller: !copy("controller"),
        cores: !copy("cores"),
        claims: !copy("claims"),
        victory_points: true,
        buildings: true,
        ..PatchFields::default()
    };
    commit_state(index, changes, source, &source_data, fields, &op.id, Some(&kept), true)?;
    let requested_name = field_str(&op.raw, "fileName").unwrap_or_else(|| format!("{new_id}-AGENT_STATE.txt"));
    let slashed = requested_name.replace('\\', "/");
    let safe_name = slashed.rsplit('/').next().unwrap_or(&slashed).to_string();
    if !safe_state_file_name(&safe_name) {
        return Err(MapError::plain("MAP_STATE_FILENAME_INVALID", "State filename is not safe"));
    }
    let states_root = index.roots.states.first().map_or("history/states", String::as_str);
    let relative_path = format!("{states_root}/{safe_name}");
    if index.active_file(&normalize_relative(&relative_path)).is_some() {
        return Err(MapError::plain("MAP_STATE_FILENAME_COLLISION", format!("State file already exists: {relative_path}")));
    }
    changes.add_text(&relative_path, compile_state(&destination, script.newline)?, &op.id);
    remap_building_position_states(index, changes, &selected_set, new_id, &op.id)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_names_numbers_and_ranges_like_the_typescript() {
        assert!(is_decimal("12") && is_decimal("1.5") && !is_decimal("1.") && !is_decimal("-1"));
        assert!(safe_state_file_name("12-AGENT_STATE.txt") && !safe_state_file_name("a b.txt") && !safe_state_file_name(".txt"));
        assert!(contiguous(&BTreeSet::from([1, 2, 3]), 1) && !contiguous(&BTreeSet::from([1, 3]), 1));
        let (kept, moved) = split_scalar(10.0, 0.5, &json!({ "method": "exact", "source": 4, "destination": 6 })).unwrap();
        assert_eq!((kept, moved), (4.0, 6.0));
        assert_eq!(split_scalar(10.0, 0.5, &json!({ "method": "exact", "source": 4, "destination": 5 })).unwrap_err().code, "MAP_DISTRIBUTION_TOTAL_MISMATCH");
        assert_eq!(split_tags(&["B".into(), "A".into()], &json!({ "method": "exact", "source": ["Z", "A", "Z"], "destination": [] })).0, ["A", "Z"]);
    }
}
