//! The request context of a map tool operation and the `OperationResult` it answers.
//!
//! Ported from `emptyServiceResult` of `src/hoi4_agent_tools/core/result.ts` and
//! `setInlineFilesScanned` of `src/hoi4_agent_tools/core/operation-result.ts`, commit `b55a8aad`.
//! The MCP shaping of the result stays with the server (ADR 0091, amendment of 2026-12-10).

use hoi4_artifacts::store::StoreLimits;
use hoi4_core::diagnostics::Diagnostic;
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::scan::Limits;
use serde_json::{Value, json};

/// `MAX_INLINE_FILES_SCANNED`.
pub const MAX_INLINE_FILES_SCANNED: usize = 12;
/// `MAX_INLINE_DIAGNOSTICS`.
pub const MAX_INLINE_DIAGNOSTICS: usize = 20;

/// What a map tool operation runs with: the resolved workspace, the tool version its provenance
/// and baseline fingerprint name, and the configured scan and artifact ceilings.
pub struct ToolContext {
    pub workspace: ToolWorkspace,
    pub tool_version: String,
    pub scan_limits: Option<Limits>,
    pub artifact_limits: Option<StoreLimits>,
}

/// `emptyServiceResult` with the code, data, files, diagnostics, artifacts and validation set,
/// and the scanned files listed as `setInlineFilesScanned` lists them.
pub fn service_result(
    workspace_id: &str,
    code: &str,
    data: Value,
    files: &[String],
    diagnostics: Vec<Diagnostic>,
    artifacts: Vec<Value>,
    validation: Value,
) -> Value {
    let mut ordered: Vec<&String> = files.iter().filter(|f| f.starts_with("mod:")).collect();
    ordered.extend(files.iter().filter(|f| !f.starts_with("mod:")));
    let inline: Vec<&String> = ordered.into_iter().take(MAX_INLINE_FILES_SCANNED).collect();
    let mut diagnostics: Vec<Value> = diagnostics.iter().map(|d| serde_json::to_value(d).unwrap_or(Value::Null)).collect();
    if files.len() > MAX_INLINE_FILES_SCANNED {
        let truncation = json!({
            "code": "MCP_INLINE_FILES_TRUNCATED",
            "severity": "info",
            "category": "configuration",
            "message": format!("Inline source inventory is limited to {MAX_INLINE_FILES_SCANNED} paths; use the linked resource for the complete inventory"),
            "details": { "total": files.len(), "returned": MAX_INLINE_FILES_SCANNED },
        });
        diagnostics.insert(0, truncation);
        diagnostics.truncate(MAX_INLINE_DIAGNOSTICS);
    }
    json!({
        "status": "ok",
        "code": code,
        "workspaceId": workspace_id,
        "filesScanned": inline,
        "proposedFiles": [],
        "changedFiles": [],
        "diagnostics": diagnostics,
        "artifacts": artifacts,
        "validation": validation,
        "blockers": [],
        "data": data,
    })
}
