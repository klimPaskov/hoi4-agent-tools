//! The map tools as engine operations (ADR 0091, amendment of 2026-12-10): `tool.map_inspect`.
//!
//! New in the all-Rust port (packet at5-map); each module names the TypeScript it ports. The
//! request is a `hoi4-core::tool::ToolRequest` with three fields beside it until the contract
//! carries them: `toolVersion` (the package version provenance and the baseline fingerprint name),
//! `scanLimits` (`maxFiles`, `maxBytes`, `maxFileBytes` of the server's configuration) and
//! `artifactLimits` (`maxBytes`, `maxEntries`, `maxSingleBytes`). The answer is the
//! `OperationResult` the TypeScript service returns before `toolResult` shapes it.

use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_core::tool::{ToolRequest, tool_op_name};
use hoi4_engine::symbol_index::scan::Limits;
use serde_json::Value;

use crate::model::MapError;

pub mod artifacts;
pub mod catalog;
pub mod inspect;
pub mod look;
pub mod render;
mod render_html;
pub mod result;
pub mod scan;

use result::ToolContext;

fn invalid(message: impl Into<String>) -> MapError {
    MapError::plain("MAP_ENGINE_REQUEST_INVALID", message)
}

/// The tool request and its context, from an engine request body.
pub fn context_of(body: &Value) -> Result<(ToolContext, Value), MapError> {
    let mut fields = body.clone();
    let mut tool_version = None;
    let mut scan_limits = None;
    let mut artifact_limits = None;
    if let Some(object) = fields.as_object_mut() {
        for framing in ["id", "op", "payload"] {
            object.remove(framing);
        }
        tool_version = object.remove("toolVersion").and_then(|v| v.as_str().map(str::to_string));
        if let Some(limits) = object.remove("scanLimits") {
            scan_limits = Some(serde_json::from_value::<Limits>(limits).map_err(|e| invalid(format!("invalid scanLimits: {e}")))?);
        }
        if let Some(limits) = object.remove("artifactLimits") {
            artifact_limits = Some(artifacts::limits_from(&limits).ok_or_else(|| invalid("invalid artifactLimits"))?);
        }
    }
    let request: ToolRequest = serde_json::from_value(fields).map_err(|e| invalid(format!("invalid tool request: {e}")))?;
    let workspace = request.workspace.ok_or_else(|| invalid("the map tools need a workspace"))?;
    let tool_version = tool_version.ok_or_else(|| invalid("the request names no toolVersion"))?;
    Ok((ToolContext { workspace, tool_version, scan_limits, artifact_limits }, request.arguments))
}

fn respond(result: Result<Value, MapError>) -> OpResponse {
    match result {
        Ok(value) => OpResponse::ok(value),
        Err(error) => OpResponse { result: Err(error.to_json()), payload: Vec::new() },
    }
}

/// `tool.map_inspect`.
pub fn map_inspect(body: &Value) -> Result<Value, MapError> {
    let (context, arguments) = context_of(body)?;
    inspect::inspect(&context, &arguments)
}

/// Adds the map tool operations.
pub fn register(registry: &mut Registry) {
    debug_assert_eq!(tool_op_name("hoi4.map_inspect"), "tool.map_inspect");
    registry.add_fn("tool.map_inspect", |_: &OpContext, request, _payload| respond(map_inspect(request)));
}
