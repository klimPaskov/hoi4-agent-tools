//! `remap_map_references`: script references to states, provinces and strategic regions moved to
//! other ids. Ported from `src/hoi4_agent_tools/map/operations.ts` (`remapScriptReferences`,
//! `applyRemapMapReferences`).

use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use serde_json::{Value, json};

use super::{Op, field_str};
use crate::model::{MapError, MapIndex};
use crate::references::script_refs::{MapReferenceEntity, ReadOnlySources, ReferenceRemapRequest, RemapEntry, plan_reference_remap};
use crate::write::changes::{Changes, current_index};
use crate::write::source::{Replacement, ScriptSource};

/// The request of the operation's `entity`, `mapping`, `readOnlySources` and `pathPrefixes`.
fn request_of(op: &Op) -> Result<ReferenceRemapRequest, MapError> {
    let invalid = |what: &str| MapError::plain("MAP_OPERATION_INVALID", format!("Operation {} needs {what}", op.id));
    let entity = field_str(&op.raw, "entity").and_then(|v| MapReferenceEntity::parse(&v)).ok_or_else(|| invalid("an entity"))?;
    let entries = op.raw["mapping"].as_array().ok_or_else(|| invalid("a mapping"))?;
    let mapping = entries
        .iter()
        .map(|entry| {
            let from = entry["from"].as_i64().ok_or_else(|| invalid("a mapping from id"))?;
            let to = match &entry["to"] {
                Value::Null => None,
                Value::Array(list) => Some(list.iter().filter_map(Value::as_i64).collect()),
                value => Some(value.as_i64().into_iter().collect()),
            };
            Ok(RemapEntry { from, to })
        })
        .collect::<Result<Vec<_>, MapError>>()?;
    let read_only_sources =
        if op.raw["readOnlySources"].as_str() == Some("override") { ReadOnlySources::Override } else { ReadOnlySources::Refuse };
    let path_prefixes = op.raw["pathPrefixes"].as_array().map_or_else(Vec::new, |p| p.iter().filter_map(Value::as_str).map(str::to_string).collect());
    Ok(ReferenceRemapRequest { entity, mapping, read_only_sources, path_prefixes })
}

/// `applyRemapMapReferences`.
pub fn apply_remap_map_references(base: &MapIndex, changes: &mut Changes, op: &Op) -> Result<(), MapError> {
    let request = request_of(op)?;
    let index = current_index(base, changes)?;
    let plan = plan_reference_remap(&index.files, &request, &mut |document, replacements| {
        let replacements: Vec<Replacement> = replacements.iter().map(|r| Replacement::new(r.start, r.end, r.text.clone())).collect();
        ScriptSource::from_bytes(document.bytes, document.path).apply(&replacements)
    })?;
    let changed = plan.files.len();
    for file in plan.files {
        changes.add_text(&file.relative_path, file.content, &op.id);
    }
    let entity = request.entity.as_str();
    for item in plan.unchanged.iter().take(20) {
        let message = format!(
            "{}:{} names {entity} {} through {}, which takes one value; it was left as it is. Point it at the successor you want.",
            item.relative_path, item.line, item.id, item.key
        );
        let mut diagnostic = Diagnostic::new("MAP_REFERENCE_NEEDS_REVIEW", Severity::Info, Category::Map, message);
        diagnostic.operation_id = Some(op.id.clone());
        diagnostic.details =
            json!({ "relativePath": item.relative_path, "line": item.line, "key": item.key, "id": item.id, "entity": entity }).as_object().cloned();
        changes.pending_diagnostics.push(diagnostic);
    }
    if changed == 0 {
        let from: Vec<i64> = request.mapping.iter().map(|entry| entry.from).collect();
        return Err(MapError::new(
            "MAP_REFERENCE_REMAP_EMPTY",
            format!("No script references the mapped {entity} IDs"),
            json!({ "entity": entity, "from": from }),
        ));
    }
    Ok(())
}
