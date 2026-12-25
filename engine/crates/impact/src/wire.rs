//! The request, answer and refusal shapes of the four tool operations.
//!
//! New in the port, adapted from `src/hoi4_agent_tools/core/result.ts` (`ServiceResult`,
//! `emptyServiceResult`, `ServiceError`) and `core/operation-result.ts` (`setInlineFilesScanned`).
//! A tool operation answers the `ServiceResult` object the TypeScript service returns before
//! `toolResult` shapes it for MCP, or an error with the upper-case code the service threw.

use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use hoi4_core::ops::OpResponse;
use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

/// `MAX_INLINE_FILES_SCANNED` of `core/operation-result.ts`.
pub const MAX_INLINE_FILES_SCANNED: usize = 100;
/// `MAX_INLINE_DIAGNOSTICS` of `core/operation-result.ts`.
pub const MAX_INLINE_DIAGNOSTICS: usize = 100;

/// `ServiceError`: a code, a message and details the caller may read.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceError {
    pub code: String,
    pub message: String,
    pub details: Map<String, Value>,
}

impl ServiceError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        ServiceError { code: code.to_string(), message: message.into(), details: Map::new() }
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.details.insert(key.to_string(), value.into());
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        if let Value::Object(map) = details {
            self.details.extend(map);
        }
        self
    }

    /// The error answer: the details sit beside `code` and `message`, which is where the resident
    /// engine client reads them from.
    pub fn response(&self) -> OpResponse {
        let mut error = Map::new();
        error.insert("code".into(), json!(self.code));
        error.insert("message".into(), json!(self.message));
        for (key, value) in &self.details {
            if key != "code" && key != "message" {
                error.insert(key.clone(), value.clone());
            }
        }
        OpResponse { result: Err(Value::Object(error)), payload: Vec::new() }
    }
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ServiceError {}

pub type Outcome<T> = Result<T, ServiceError>;

/// A request body decoded for one tool: the arguments (with the TypeScript defaults) and the
/// resolved workspace.
pub struct Call<A> {
    pub arguments: A,
    pub workspace: ToolWorkspace,
}

/// Reads the request of a tool operation.
pub fn read_call<A: DeserializeOwned>(request: &Value) -> Outcome<Call<A>> {
    let parsed: ToolRequest = serde_json::from_value(request.clone())
        .map_err(|error| ServiceError::new("invalid_request", format!("invalid tool request: {error}")))?;
    let workspace = parsed.workspace.ok_or_else(|| ServiceError::new("invalid_request", "the tool request names no workspace"))?;
    let arguments = serde_json::from_value(parsed.arguments)
        .map_err(|error| ServiceError::new("invalid_request", format!("invalid tool arguments: {error}")))?;
    Ok(Call { arguments, workspace })
}

/// A `ServiceResult` under construction (`emptyServiceResult` and the fields a service sets).
#[derive(Clone, Debug)]
pub struct ServiceResult {
    pub status: &'static str,
    pub code: String,
    pub workspace_id: String,
    pub files_scanned: Vec<String>,
    pub proposed_files: Vec<String>,
    pub changed_files: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub artifacts: Vec<Value>,
    pub validation: Value,
    pub data: Value,
}

impl ServiceResult {
    pub fn empty(workspace_id: &str, data: Value) -> Self {
        ServiceResult {
            status: "ok",
            code: "OK".into(),
            workspace_id: workspace_id.to_string(),
            files_scanned: Vec::new(),
            proposed_files: Vec::new(),
            changed_files: Vec::new(),
            diagnostics: Vec::new(),
            artifacts: Vec::new(),
            validation: json!({ "passed": true, "checks": [] }),
            data,
        }
    }

    /// `setInlineFilesScanned`: mod files first, at most [`MAX_INLINE_FILES_SCANNED`], and a
    /// truncation note when there are more.
    pub fn set_inline_files_scanned(&mut self, files: &[String]) {
        let ordered: Vec<&String> = files.iter().filter(|file| file.starts_with("mod:")).chain(files.iter().filter(|file| !file.starts_with("mod:"))).collect();
        self.files_scanned = ordered.iter().take(MAX_INLINE_FILES_SCANNED).map(|file| (*file).clone()).collect();
        if files.len() <= MAX_INLINE_FILES_SCANNED {
            return;
        }
        let mut note = Diagnostic::new(
            "MCP_INLINE_FILES_TRUNCATED",
            Severity::Info,
            Category::Configuration,
            format!("Inline source inventory is limited to {MAX_INLINE_FILES_SCANNED} paths; use the linked resource for the complete inventory"),
        );
        let mut details = Map::new();
        details.insert("total".into(), json!(files.len()));
        details.insert("returned".into(), json!(MAX_INLINE_FILES_SCANNED));
        note.details = Some(details);
        self.diagnostics.insert(0, note);
        self.diagnostics.truncate(MAX_INLINE_DIAGNOSTICS);
    }

    /// The object `JSON.stringify` of the TypeScript result gives, with its key order.
    pub fn to_value(&self) -> Value {
        json!({
            "status": self.status,
            "code": self.code,
            "workspaceId": self.workspace_id,
            "filesScanned": self.files_scanned,
            "proposedFiles": self.proposed_files,
            "changedFiles": self.changed_files,
            "diagnostics": self.diagnostics,
            "artifacts": self.artifacts,
            "validation": self.validation,
            "blockers": [],
            "data": self.data,
        })
    }

    pub fn response(&self) -> OpResponse {
        OpResponse::ok(self.to_value())
    }
}

/// Turns the outcome of a tool into the engine answer.
pub fn answer(outcome: Outcome<ServiceResult>) -> OpResponse {
    match outcome {
        Ok(result) => result.response(),
        Err(error) => error.response(),
    }
}

/// `value.slice(0, units)` on UTF-16 code units, kept on a character boundary.
pub fn slice_units(text: &str, units: usize) -> &str {
    let mut count = 0;
    for (offset, character) in text.char_indices() {
        count += character.len_utf16();
        if count > units {
            return &text[..offset];
        }
    }
    text
}

/// `internalServiceError` for an unexpected failure such as a `RangeError`.
pub fn internal_error(kind: &str, message: &str) -> ServiceError {
    let suffix = if message.is_empty() { String::new() } else { format!(": {message}") };
    ServiceError::new(
        "INTERNAL_ERROR",
        format!("Unexpected {kind}{suffix}. Retry once with a narrower selector; if it repeats, report this message with the tool name and arguments."),
    )
}
