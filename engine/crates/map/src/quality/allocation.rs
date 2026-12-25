//! Deterministic state ids, province ids and province colours, and the allocation preview of
//! `hoi4.map_inspect`.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`rootEvidence`, `contiguous`,
//! `maximumObservedId`, `allocateStateId`, `allocateProvince`, `allocateMapIdentifiers`), commit
//! `b55a8aad`. The rewrite operations reuse [`allocate_state_id`] and [`allocate_province`]: an
//! allocation always scans every root, so a new id never collides with a lower layer.

use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use hoi4_core::files::ScannedFile;
use serde::Serialize;
use serde_json::{Value, json};

use crate::model::{MapError, MapIndex, normalized_path, root_kind_name};
use crate::parse::bmp::Rgb;
use crate::parse::records;
use crate::parse::script::with_script;

const MAX_ID: i64 = 2_147_483_647;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// One root layer's share of the ids an allocation looked at.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RootEvidence {
    pub root_kind: String,
    pub load_order: u32,
    pub source_count: usize,
    pub sample_path: String,
    pub maximum_id: i64,
}

/// `AllocationEvidence`.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AllocationEvidence {
    pub kind: &'static str,
    pub allocated: Value,
    pub strategy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highest_observed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contiguous_before: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occupied_count: Option<usize>,
    pub roots: Vec<RootEvidence>,
}

/// `rootEvidence`: the ids a scan found, grouped by root kind and load order.
pub fn root_evidence(records: &[(i64, &ScannedFile)]) -> Vec<RootEvidence> {
    struct Group {
        root_kind: &'static str,
        load_order: u32,
        source_paths: HashSet<String>,
        sample_path: String,
        maximum_id: i64,
    }
    let mut order: Vec<(String, Group)> = Vec::new();
    for (id, file) in records {
        let key = format!("{}:{}", root_kind_name(file.root_kind), file.load_order);
        match order.iter_mut().find(|(k, _)| *k == key) {
            None => order.push((
                key,
                Group {
                    root_kind: root_kind_name(file.root_kind),
                    load_order: file.load_order,
                    source_paths: HashSet::from([file.display_path.clone()]),
                    sample_path: file.display_path.clone(),
                    maximum_id: *id,
                },
            )),
            Some((_, group)) => {
                group.source_paths.insert(file.display_path.clone());
                if compare_code_units(&file.display_path, &group.sample_path).is_lt() {
                    group.sample_path = file.display_path.clone();
                }
                group.maximum_id = group.maximum_id.max(*id);
            }
        }
    }
    let mut groups: Vec<RootEvidence> = order
        .into_iter()
        .map(|(_, g)| RootEvidence {
            root_kind: g.root_kind.to_string(),
            load_order: g.load_order,
            source_count: g.source_paths.len(),
            sample_path: g.sample_path,
            maximum_id: g.maximum_id,
        })
        .collect();
    groups.sort_by(|l, r| l.load_order.cmp(&r.load_order).then_with(|| compare_code_units(&l.root_kind, &r.root_kind)));
    groups
}

/// `contiguous`: whether the distinct ids run `start`, `start + 1`, and so on without a gap.
fn contiguous(ids: &[i64], start: i64) -> bool {
    if ids.is_empty() {
        return true;
    }
    let mut sorted: Vec<i64> = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut expected = start;
    for id in sorted {
        if id != expected {
            return false;
        }
        expected += 1;
    }
    true
}

/// `maximumObservedId`.
pub fn maximum_observed_id(values: &[i64], fallback: i64) -> Result<i64, MapError> {
    let mut maximum = fallback;
    for &value in values {
        if value.abs() > MAX_SAFE_INTEGER {
            return Err(MapError::plain("MAP_ID_INVALID", "Scanned map ID is not a safe integer"));
        }
        maximum = maximum.max(value);
    }
    Ok(maximum)
}

/// Every state of every source file under the configured state roots (`statesAcrossRoots`), as
/// its id and the index of its file.
fn states_across_roots(index: &MapIndex) -> Vec<(i64, usize)> {
    let roots: Vec<String> = index
        .roots
        .states
        .iter()
        .map(|root| {
            let path = normalized_path(root);
            path.strip_suffix('/').unwrap_or(&path).to_string()
        })
        .collect();
    let in_roots = |relative: &str| {
        let value = normalized_path(relative);
        roots.iter().any(|root| value == *root || value.starts_with(&format!("{root}/")))
    };
    let mut found = Vec::new();
    for (at, file) in index.files.iter().enumerate() {
        if !in_roots(&file.relative_path) {
            continue;
        }
        let mut sink = Vec::new();
        let state = with_script(&file.bytes, &file.display_path, |script| records::parse_state(script, &mut sink, None));
        if let Some(state) = state {
            found.push((state.id, at));
        }
    }
    found
}

/// The definitions of every root with the file each came from (`definitionsAcrossRoots`).
fn definitions_across_roots(index: &MapIndex) -> Vec<(i64, Rgb, usize)> {
    let by_path: HashMap<&str, usize> = index.files.iter().enumerate().map(|(at, file)| (file.display_path.as_str(), at)).collect();
    index
        .definitions_across_roots
        .iter()
        .filter_map(|definition| {
            let path = index.documents.get(definition.document)?.path.as_str();
            Some((definition.id, definition.color, *by_path.get(path)?))
        })
        .collect()
}

/// `allocateStateId`: the lowest unused positive state id across every root, or the requested id
/// after the same scan.
pub fn allocate_state_id(index: &MapIndex, requested: Option<i64>) -> Result<(i64, AllocationEvidence), MapError> {
    let across = states_across_roots(index);
    let ids: Vec<i64> = across.iter().map(|(id, _)| *id).collect();
    let highest = maximum_observed_id(&ids, 0)?;
    let used: HashSet<i64> = ids.iter().copied().collect();
    let evidence_roots = || root_evidence(&across.iter().map(|(id, file)| (*id, &index.files[*file])).collect::<Vec<_>>());
    if let Some(requested) = requested {
        if requested <= 0 || requested > MAX_ID {
            return Err(MapError::plain("MAP_STATE_ID_INVALID", "Explicit state ID must be a positive integer"));
        }
        if used.contains(&requested) {
            let mut sources: Vec<&str> = across.iter().filter(|(id, _)| *id == requested).map(|(_, file)| index.files[*file].display_path.as_str()).collect();
            sources.sort_by(|a, b| compare_code_units(a, b));
            return Err(MapError::new(
                if index.has_state(requested) { "MAP_STATE_ID_COLLISION" } else { "MAP_DEPENDENCY_STATE_ID_CONFLICT" },
                format!("Explicit state ID {requested} is already present in a scanned root"),
                json!({ "stateId": requested, "sources": sources }),
            ));
        }
        return Ok((
            requested,
            AllocationEvidence {
                kind: "state-id",
                allocated: json!(requested),
                strategy: "explicit-request-after-full-scan".into(),
                highest_observed: Some(highest),
                contiguous_before: None,
                probes: Some(used.len()),
                occupied_count: None,
                roots: evidence_roots(),
            },
        ));
    }
    if highest >= MAX_ID {
        return Err(MapError::plain("MAP_STATE_ID_EXHAUSTED", "No safe state ID remains available"));
    }
    let mut id = 1i64;
    let mut probes = 1usize;
    while used.contains(&id) {
        id += 1;
        probes += 1;
    }
    Ok((
        id,
        AllocationEvidence {
            kind: "state-id",
            allocated: json!(id),
            strategy: "lowest-positive-unused-active-id-across-roots".into(),
            highest_observed: Some(highest),
            contiguous_before: Some(contiguous(&used.iter().copied().collect::<Vec<_>>(), 1)),
            probes: Some(probes),
            occupied_count: None,
            roots: evidence_roots(),
        },
    ))
}

/// `allocateProvince`: the next contiguous province id and an unused province colour, or the
/// requested id after the same scan.
pub fn allocate_province(index: &MapIndex, requested: Option<i64>) -> Result<(i64, Rgb, Vec<AllocationEvidence>), MapError> {
    let ids: Vec<i64> = index.definitions.iter().map(|d| d.id).collect();
    let highest = maximum_observed_id(&ids, -1)?;
    let contiguous_before = contiguous(&ids, 0);
    if !contiguous_before {
        return Err(MapError::plain("MAP_PROVINCE_ID_GAP", "Province IDs must be contiguous before a new ID can be allocated"));
    }
    let across = definitions_across_roots(index);
    let mut id = highest + 1;
    let mut id_strategy = "maximum-active-id-plus-one-across-roots";
    if let Some(requested) = requested {
        if requested < 0 || requested > MAX_ID {
            return Err(MapError::plain("MAP_PROVINCE_ID_INVALID", "Explicit province ID must be a nonnegative integer"));
        }
        if across.iter().any(|(existing, _, _)| *existing == requested) {
            let mut sources: Vec<&str> =
                across.iter().filter(|(existing, _, _)| *existing == requested).map(|(_, _, file)| index.files[*file].display_path.as_str()).collect();
            sources.sort_by(|a, b| compare_code_units(a, b));
            return Err(MapError::new(
                if index.definition(requested).is_some() { "MAP_PROVINCE_ID_COLLISION" } else { "MAP_DEPENDENCY_PROVINCE_ID_CONFLICT" },
                format!("Explicit province ID {requested} is already present in a scanned root"),
                json!({ "provinceId": requested, "sources": sources }),
            ));
        }
        if requested != highest + 1 {
            return Err(MapError::plain(
                "MAP_PROVINCE_ID_NOT_CONTIGUOUS",
                format!("Explicit province ID must be {} to preserve contiguous province definitions", highest + 1),
            ));
        }
        id = requested;
        id_strategy = "explicit-request-after-full-scan";
    }
    if id > MAX_ID {
        return Err(MapError::plain("MAP_PROVINCE_ID_EXHAUSTED", "No safe province ID remains available"));
    }
    let definition_path = index.definition_file.map(|f| index.files[f].display_path.as_str());
    if let Some((_, _, file)) = across.iter().find(|(existing, _, file)| *existing == id && Some(index.files[*file].display_path.as_str()) != definition_path) {
        return Err(MapError::new(
            "MAP_DEPENDENCY_PROVINCE_ID_CONFLICT",
            format!("Next contiguous province ID {id} collides with a lower-load-order definition"),
            json!({ "provinceId": id, "source": index.files[*file].display_path }),
        ));
    }
    let mut occupied: HashSet<u32> = across.iter().map(|(_, color, _)| color.packed()).collect();
    if let Some(raster) = &index.raster {
        for unknown in &raster.inner.unknown_colors {
            occupied.insert(unknown.rgb);
        }
    }
    let seed = i64::from_str_radix(&sha256_hex(format!("province-color:{id}").as_bytes())[..6], 16).unwrap_or(0);
    let roots = || root_evidence(&across.iter().map(|(id, _, file)| (*id, &index.files[*file])).collect::<Vec<_>>());
    let mut probes = 0i64;
    while probes < 0xff_ff_ff {
        let candidate = ((seed + probes) % 0xff_ff_ff) + 1;
        let color = Rgb { r: ((candidate >> 16) & 0xff) as u8, g: ((candidate >> 8) & 0xff) as u8, b: (candidate & 0xff) as u8 };
        if !occupied.contains(&color.packed()) {
            return Ok((
                id,
                color,
                vec![
                    AllocationEvidence {
                        kind: "province-id",
                        allocated: json!(id),
                        strategy: id_strategy.into(),
                        highest_observed: Some(highest),
                        contiguous_before: Some(contiguous_before),
                        probes: None,
                        occupied_count: None,
                        roots: roots(),
                    },
                    AllocationEvidence {
                        kind: "province-color",
                        allocated: json!(color.key()),
                        strategy: "sha256-seeded-linear-probe-excluding-definition-and-bitmap-colors".into(),
                        highest_observed: None,
                        contiguous_before: None,
                        probes: Some(probes as usize + 1),
                        occupied_count: Some(occupied.len()),
                        roots: roots(),
                    },
                ],
            ));
        }
        probes += 1;
    }
    Err(MapError::plain("MAP_PROVINCE_COLOR_EXHAUSTED", "No unused 24-bit province color remains"))
}

/// What an allocation preview answers.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MapAllocationResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub province_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<Value>,
    pub evidence: Vec<AllocationEvidence>,
}

/// An id from a request value: a missing value is `None`, a value that is no integer is the
/// id `requested` cannot be (refused by the allocation with the id's own code).
fn requested_id(request: &Value) -> Result<Option<i64>, i64> {
    match request.get("requestedId") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_i64().map(Some).ok_or(-1),
    }
}

/// `allocateMapIdentifiers`: previews deterministic identifiers only after the complete active
/// map index has been scanned. `request` is `{ kind: 'state', requestedId? }` or
/// `{ kind: 'province', requestedId?, requestedColor? }`.
pub fn allocate_map_identifiers(index: &MapIndex, request: &Value) -> Result<MapAllocationResult, MapError> {
    let requested = requested_id(request);
    if request["kind"] == "state" {
        let (id, evidence) = match requested {
            Ok(requested) => allocate_state_id(index, requested)?,
            Err(_) => return Err(MapError::plain("MAP_STATE_ID_INVALID", "Explicit state ID must be a positive integer")),
        };
        return Ok(MapAllocationResult { state_id: Some(id), province_id: None, color: None, evidence: vec![evidence] });
    }
    let requested = match requested {
        Ok(requested) => requested,
        Err(_) => return Err(MapError::plain("MAP_PROVINCE_ID_INVALID", "Explicit province ID must be a nonnegative integer")),
    };
    let (id, color, evidence) = allocate_province(index, requested)?;
    let Some(requested_color) = request.get("requestedColor").filter(|c| !c.is_null()) else {
        return Ok(MapAllocationResult { state_id: None, province_id: Some(id), color: Some(json!({ "r": color.r, "g": color.g, "b": color.b })), evidence });
    };
    let channel = |name: &str| requested_color[name].as_f64().filter(|v| v.fract() == 0.0 && *v >= 0.0 && *v <= 255.0).map(|v| v as u8);
    let parsed = (channel("r"), channel("g"), channel("b"));
    let (Some(r), Some(g), Some(b)) = parsed else {
        return Err(MapError::plain("MAP_PROVINCE_COLOR_INVALID", "Explicit province color must be a non-black 24-bit RGB value"));
    };
    if r == 0 && g == 0 && b == 0 {
        return Err(MapError::plain("MAP_PROVINCE_COLOR_INVALID", "Explicit province color must be a non-black 24-bit RGB value"));
    }
    let explicit = Rgb { r, g, b };
    let key = explicit.key();
    let cross_root = definitions_across_roots(index).into_iter().find(|(_, color, _)| color.packed() == explicit.packed());
    let in_bitmap = index.raster.as_ref().is_some_and(|raster| raster.inner.unknown_colors.iter().any(|unknown| unknown.rgb == explicit.packed()));
    if cross_root.is_some() || in_bitmap {
        let dependency = cross_root.is_some() && index.definition_by_color(explicit.packed()).is_none();
        let details = match &cross_root {
            Some((_, _, file)) => json!({ "source": index.files[*file].display_path }),
            None => json!({}),
        };
        return Err(MapError::new(
            if dependency { "MAP_DEPENDENCY_PROVINCE_COLOR_CONFLICT" } else { "MAP_PROVINCE_COLOR_DUPLICATE" },
            format!("Explicit province color {key} is already used in a scanned source"),
            details,
        ));
    }
    let evidence = evidence
        .into_iter()
        .map(|mut entry| {
            if entry.kind == "province-color" {
                entry.allocated = json!(key);
                entry.strategy = "explicit-request-after-full-scan".into();
            }
            entry
        })
        .collect();
    Ok(MapAllocationResult { state_id: None, province_id: Some(id), color: Some(json!({ "r": r, "g": g, "b": b })), evidence })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contiguous_ids_have_no_gap() {
        assert!(contiguous(&[], 0));
        assert!(contiguous(&[2, 0, 1, 1], 0));
        assert!(!contiguous(&[0, 2], 0));
        assert!(!contiguous(&[1, 2], 0));
    }

    #[test]
    fn a_huge_id_is_refused() {
        assert_eq!(maximum_observed_id(&[1, 5, 3], 0).unwrap(), 5);
        assert_eq!(maximum_observed_id(&[], -1).unwrap(), -1);
        assert_eq!(maximum_observed_id(&[i64::MAX], 0).unwrap_err().code, "MAP_ID_INVALID");
    }
}
