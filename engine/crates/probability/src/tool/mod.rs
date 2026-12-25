//! The tool layer of the probability analyzer: `tool.probability_inspect` and
//! `tool.probability_analyze` (ADR 0091 amendment of 2026-12-10, packet at5-p7).
//!
//! Ported from `src/hoi4_agent_tools/probability/{service,operations,render}.ts`, the scan
//! patterns of `core/domain-scan-patterns.ts` and the result shaping of `core/result.ts`. The
//! operations answer the `OperationResult` object the TypeScript service returned before
//! `toolResult` shaped it for MCP, or an error with the same upper-case code the TypeScript
//! service threw. The analysis itself stays in the sibling modules of this crate.
//!
//! * [`scan`]: the workspace scan (files, SHA-256, revision), domain scan patterns.
//! * [`store`]: artifacts through `hoi4-artifacts`.
//! * [`diagnostics`]: the diagnostics, thresholds and candidate filters of the result.
//! * [`service`]: the `ProbabilityAnalyzer` flows (inspect, evaluate, sweep, simulate, sequence,
//!   compare, render) and the analysis cache.
//! * [`render`]: the SVG, PNG and HTML visualizations.
//! * [`operations`]: request defaults and the `OperationResult` of both tools.

use std::sync::OnceLock;

use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_core::tool::{ToolRequest, ToolWorkspace, tool_op_name};
use serde_json::{Map, Value, json};

use crate::source_analysis::ServiceError;

pub mod diagnostics;
pub mod operations;
pub mod render;
pub mod scan;
pub mod service;
pub mod store;

/// `ServiceError` of `core/result.ts`: a stable upper-case code, a message and details.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    pub details: Map<String, Value>,
}

impl ToolError {
    pub fn new(code: &str, message: impl Into<String>) -> ToolError {
        ToolError { code: code.to_string(), message: message.into(), details: Map::new() }
    }

    pub fn with_details(code: &str, message: impl Into<String>, details: Value) -> ToolError {
        let details = match details {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        ToolError { code: code.to_string(), message: message.into(), details }
    }

    /// The error object an operation answers: `code`, `message` and the details spread in, which
    /// is the shape the engine client turns back into a service error.
    pub fn into_response(self) -> OpResponse {
        let mut body = Map::new();
        body.insert("code".into(), Value::from(self.code));
        body.insert("message".into(), Value::from(self.message));
        for (key, value) in self.details {
            if key != "code" && key != "message" {
                body.insert(key, value);
            }
        }
        OpResponse { result: Err(Value::Object(body)), payload: Vec::new() }
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ToolError {}

impl From<ServiceError> for ToolError {
    fn from(error: ServiceError) -> ToolError {
        ToolError {
            code: error.code,
            message: error.message,
            details: error.details.map(|map| map.into_iter().collect()).unwrap_or_default(),
        }
    }
}

pub type ToolResult<T> = Result<T, ToolError>;

/// One tool call: the resolved workspace and what the scan needs from it.
pub struct ToolCtx {
    pub workspace: ToolWorkspace,
    pub roots: Vec<scan::ScanRoot>,
    /// `registration.roots` of the workspace: the folders each content kind lives under.
    pub registration_roots: scan::RegistrationRoots,
    pub limits: hoi4_engine::symbol_index::Limits,
}

impl ToolCtx {
    /// Reads the workspace of a tool request. A request without one is refused.
    pub fn from_request(request: &ToolRequest) -> ToolResult<ToolCtx> {
        let workspace = request
            .workspace
            .clone()
            .ok_or_else(|| ToolError::new("WORKSPACE_REQUIRED", "This tool needs a resolved workspace"))?;
        let roots = scan::roots_of(&workspace)?;
        let registration_roots = scan::registration_roots_of(&workspace);
        Ok(ToolCtx { workspace, roots, registration_roots, limits: hoi4_engine::symbol_index::Limits::default() })
    }

    pub fn workspace_id(&self) -> &str {
        &self.workspace.id
    }
}

/// The engine operations of this crate (`probability.*`), answered in this process. The tool
/// layer calls them with the request bodies of `engine-analysis.ts`; the scan travels as file
/// metadata and each operation reads and verifies the files itself.
pub fn call_op(name: &str, body: Value) -> ToolResult<Value> {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| {
        let mut registry = Registry::new();
        crate::ops::register(&mut registry);
        registry
    });
    let answer = registry
        .dispatch(name, &OpContext::default(), &body, &[])
        .ok_or_else(|| ToolError::new("ENGINE_UNAVAILABLE", format!("the engine operation {name} is not registered")))?;
    match answer.result {
        Ok(_) => serde_json::from_slice(&answer.payload)
            .map_err(|error| ToolError::new("ENGINE_UNAVAILABLE", format!("{name} answered out of shape: {error}"))),
        Err(error) => Err(ToolError {
            code: error.get("code").and_then(Value::as_str).unwrap_or("INTERNAL").to_string(),
            message: error.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
            details: error
                .as_object()
                .map(|map| map.iter().filter(|(key, _)| *key != "code" && *key != "message").map(|(key, value)| (key.clone(), value.clone())).collect())
                .unwrap_or_default(),
        }),
    }
}

/// `emptyServiceResult` of `core/result.ts`.
pub fn empty_service_result(workspace_id: &str, data: Value) -> Map<String, Value> {
    let mut result = Map::new();
    result.insert("status".into(), json!("ok"));
    result.insert("code".into(), json!("OK"));
    result.insert("workspaceId".into(), json!(workspace_id));
    result.insert("filesScanned".into(), json!([]));
    result.insert("proposedFiles".into(), json!([]));
    result.insert("changedFiles".into(), json!([]));
    result.insert("diagnostics".into(), json!([]));
    result.insert("artifacts".into(), json!([]));
    result.insert("validation".into(), json!({ "passed": true, "checks": [] }));
    result.insert("blockers".into(), json!([]));
    result.insert("data".into(), data);
    result
}

/// `setInlineFilesScanned` of `core/operation-result.ts`: mod files first, at most 12 inline, and
/// a truncation diagnostic in front of the others (at most 20 diagnostics).
pub fn set_inline_files_scanned(result: &mut Map<String, Value>, files: &[String]) {
    const MAX_INLINE_FILES_SCANNED: usize = 12;
    const MAX_INLINE_DIAGNOSTICS: usize = 20;
    let ordered: Vec<&String> = files.iter().filter(|file| file.starts_with("mod:")).chain(files.iter().filter(|file| !file.starts_with("mod:"))).collect();
    result.insert("filesScanned".into(), Value::from(ordered.iter().take(MAX_INLINE_FILES_SCANNED).map(|file| Value::from((*file).clone())).collect::<Vec<_>>()));
    if files.len() <= MAX_INLINE_FILES_SCANNED {
        return;
    }
    let truncation = json!({
        "code": "MCP_INLINE_FILES_TRUNCATED",
        "severity": "info",
        "category": "configuration",
        "message": format!("Inline source inventory is limited to {MAX_INLINE_FILES_SCANNED} paths; use the linked resource for the complete inventory"),
        "details": { "total": files.len(), "returned": MAX_INLINE_FILES_SCANNED },
    });
    let mut diagnostics = vec![truncation];
    if let Some(Value::Array(existing)) = result.get("diagnostics") {
        diagnostics.extend(existing.iter().cloned());
    }
    diagnostics.truncate(MAX_INLINE_DIAGNOSTICS);
    result.insert("diagnostics".into(), Value::Array(diagnostics));
}

/// Registers `tool.probability_inspect` and `tool.probability_analyze`.
pub fn register(registry: &mut Registry) {
    // The names are fixed by `tool_op_name`; the strings are static so the registry can keep them.
    debug_assert_eq!(tool_op_name("hoi4.probability_inspect"), "tool.probability_inspect");
    debug_assert_eq!(tool_op_name("hoi4.probability_analyze"), "tool.probability_analyze");
    registry.add_fn("tool.probability_inspect", |_, request, _| operations::run_tool("inspect", request));
    registry.add_fn("tool.probability_analyze", |_, request, _| operations::run_tool("analyze", request));
}
