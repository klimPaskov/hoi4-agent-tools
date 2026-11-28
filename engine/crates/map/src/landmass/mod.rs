//! `map.add_landmass` (packet T4): an island with relief on the existing map, as one rewrite plan.
//!
//! The request carries the scanned map files (by path, as `map.validate` takes them), the source
//! roots and one `add_landmass` operation; a mask image's bytes follow the map files' bytes in the
//! payload. The answer header lists every file of the plan with the
//! SHA-256 of the source it replaces (`null` for a file new to the mod) and its byte length; the
//! payload holds the new bytes in that order. Nothing is written here: the caller's rewrite
//! engine validates the whole map against its baseline and writes the plan as one transaction.

pub mod mask;
pub mod partition;
pub mod plan;
pub mod raster;
pub mod request;
pub mod text;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::model::{MapError, MapIndex, SourceRoots};
use crate::{FileEntry, invalid, scanned_files};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LandmassRequest {
    files: Vec<FileEntry>,
    #[serde(default)]
    source_roots: Option<SourceRoots>,
    operation: Value,
}

/// `map.add_landmass`: the plan's header and the concatenated new bytes.
pub fn add_landmass_op(request: &Value, payload: &[u8]) -> Result<(Value, Vec<u8>), MapError> {
    let mut request = request.clone();
    if let Some(fields) = request.as_object_mut() {
        for framing in ["id", "op", "payload"] {
            fields.remove(framing);
        }
    }
    let request: LandmassRequest = serde_json::from_value(request).map_err(|e| invalid(format!("invalid add_landmass request: {e}")))?;
    let raw_geography = request.operation.get("geography").cloned().unwrap_or(Value::Null);
    let operation: request::AddLandmass = serde_json::from_value(request.operation)
        .map_err(|e| MapError::new("MAP_LANDMASS_REQUEST_INVALID", format!("invalid add_landmass operation: {e}"), json!({})))?;
    if operation.kind.as_deref().is_some_and(|kind| kind != "add_landmass") {
        return Err(MapError::new("MAP_LANDMASS_REQUEST_INVALID", "map.add_landmass plans only add_landmass operations", json!({ "kind": operation.kind })));
    }
    let (files, used) = scanned_files(&request.files, payload)?;
    let index = MapIndex::build(files, request.source_roots.unwrap_or_default())?;
    let mask = operation.mask_image.as_ref().map_or(Ok(&[][..]), |image| {
        used.checked_add(image.size as usize)
            .filter(|&end| end <= payload.len())
            .map(|end| &payload[used..end])
            .ok_or_else(|| invalid("the payload ends inside the mask image"))
    })?;
    let plan = plan::plan_add_landmass(&index, &raw_geography, &operation, mask)?;
    let mut bytes = Vec::new();
    let files: Vec<Value> = plan
        .files
        .iter()
        .map(|file| {
            bytes.extend_from_slice(&file.content);
            json!({ "relativePath": file.relative_path, "beforeSha256": file.before_sha256, "length": file.content.len(), "mediaType": file.media_type })
        })
        .collect();
    let b = plan.bounds;
    Ok((
        json!({
            "files": files,
            "summary": plan.summary,
            "warnings": plan.warnings,
            "changedBounds": { "minX": b.min_x, "minY": b.min_y, "maxX": b.max_x, "maxY": b.max_y, "count": plan.changed_pixels },
        }),
        bytes,
    ))
}
