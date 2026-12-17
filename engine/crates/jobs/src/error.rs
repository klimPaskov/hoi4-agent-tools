//! The refusal type of the job code.
//!
//! Adapted from `src/hoi4_agent_tools/core/result.ts` (`ServiceError`), commit `b55a8aad`.

use std::fmt;

use hoi4_core::plan::Refusal;
use serde_json::{Map, Value, json};

/// The code of an aborted wait or operation (`AbortError` in the TypeScript server).
pub const ABORT_CODE: &str = "ABORT_ERROR";

/// A stable upper-case `code`, a message and public details: the TypeScript `ServiceError`.
#[derive(Debug, Clone, PartialEq)]
pub struct JobError {
    pub code: String,
    pub message: String,
    pub details: Map<String, Value>,
}

pub type JobResult<T> = Result<T, JobError>;

impl JobError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_owned(), message: message.into(), details: Map::new() }
    }

    pub fn with_details(code: &str, message: impl Into<String>, details: Map<String, Value>) -> Self {
        Self { code: code.to_owned(), message: message.into(), details }
    }

    /// The error a cancelled wait raises.
    pub fn aborted(message: &str) -> Self {
        Self::new(ABORT_CODE, message)
    }

    pub fn is_abort(&self) -> bool {
        self.code == ABORT_CODE
    }

    pub fn is(&self, code: &str) -> bool {
        self.code == code
    }

    /// An operating-system failure that is not a refusal: the code is `IO_<KIND>`.
    pub fn io(context: &str, error: &std::io::Error) -> Self {
        Self::new("JOB_IO_FAILED", format!("{context}: {}", error.kind()))
    }

    /// The `{ code, message, ...details }` body of an engine operation error.
    pub fn to_op_error(&self) -> Value {
        let mut body = Map::new();
        body.insert("code".into(), json!(self.code));
        body.insert("message".into(), json!(self.message));
        for (key, value) in &self.details {
            if key != "code" && key != "message" {
                body.insert(key.clone(), value.clone());
            }
        }
        Value::Object(body)
    }
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for JobError {}

impl From<Refusal> for JobError {
    fn from(refusal: Refusal) -> Self {
        Self::new(&refusal.code, refusal.message)
    }
}
