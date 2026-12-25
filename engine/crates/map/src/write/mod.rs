//! Map writer: the rewrite plan of `hoi4.map_rewrite` (packet at5-map-write).
//!
//! - [`source`]: script and line-table sources, edited with their bytes, encoding and newline
//!   style kept.
//! - [`changes`]: the changes of a plan and the index they give.
//! - [`state`]: state and strategic-region files, compiled or patched.
//! - [`plan`]: every operation in order ([`crate::ops`]), with blockers and the closing checks.
//!
//! Engine operation:
//!
//! - `map.plan`: the plan of `operations` over the files in the request (given as `map.index`
//!   takes them). The answer header lists each change (`relativePath`, `operationIds`,
//!   `mediaType`, `sha256` and `length` of the new bytes, or `removed`), the diagnostics,
//!   blockers, allocations, expected changed bounds and manifest operations; the payload holds
//!   the new bytes in that order. Nothing is written: the plan goes to the rewrite engine.

pub mod changes;
pub mod plan;
pub mod source;
pub mod state;

use hoi4_core::canonical::sha256_hex;
use hoi4_core::ops::{OpContext, OpResponse, Registry};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::model::{MapError, MapIndex, SourceRoots};
use crate::{FileEntry, invalid, scanned_files};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanRequest {
    files: Vec<FileEntry>,
    #[serde(default)]
    source_roots: Option<SourceRoots>,
    operations: Vec<Value>,
}

/// `map.plan`: the plan's header and the concatenated new bytes.
pub fn plan_op(request: &Value, payload: &[u8]) -> Result<(Value, Vec<u8>), MapError> {
    let mut request = request.clone();
    if let Some(fields) = request.as_object_mut() {
        for framing in ["id", "op", "payload"] {
            fields.remove(framing);
        }
    }
    let request: PlanRequest = serde_json::from_value(request).map_err(|e| invalid(format!("invalid map plan request: {e}")))?;
    let (files, _) = scanned_files(&request.files, payload)?;
    let index = MapIndex::build(files, request.source_roots.unwrap_or_default())?;
    let planned = plan::plan_map_operations(&index, &request.operations)?;
    let mut bytes = Vec::new();
    let changes: Vec<Value> = planned
        .changes
        .iter()
        .map(|change| {
            let mut entry = json!({ "relativePath": change.relative_path, "operationIds": change.operation_ids, "mediaType": change.media_type });
            match &change.content {
                Some(content) => {
                    entry["sha256"] = json!(sha256_hex(content));
                    entry["length"] = json!(content.len());
                    bytes.extend_from_slice(content);
                }
                None => entry["removed"] = json!(true),
            }
            entry
        })
        .collect();
    let mut header = json!({
        "changes": changes,
        "diagnostics": planned.diagnostics,
        "blockers": planned.blockers,
        "allocations": planned.allocations,
        "operations": planned.operations,
    });
    if let Some(bounds) = planned.expected_changed_bounds {
        header["expectedChangedBounds"] = json!(bounds);
    }
    if !planned.territory.is_empty() {
        header["territory"] = json!(planned.territory);
    }
    if !planned.world_outputs.is_empty() {
        header["worldOutputs"] = json!(planned.world_outputs);
    }
    Ok((header, bytes))
}

/// Adds the writer's engine operations; `lib.rs`'s `register` calls it.
pub fn register(registry: &mut Registry) {
    registry.add_fn("map.plan", |_: &OpContext, request, payload| match plan_op(request, payload) {
        Ok((header, bytes)) => OpResponse::ok_with_payload(header, bytes),
        Err(error) => OpResponse { result: Err(error.to_json()), payload: Vec::new() },
    });
}
