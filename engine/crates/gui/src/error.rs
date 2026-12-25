//! The error every GUI function returns: an upper-case code, a message and details, the shape of
//! the TypeScript `ServiceError` (`core/result.ts`).

use std::fmt;

use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct GuiError {
    pub code: String,
    pub message: String,
    pub details: Option<Map<String, Value>>,
}

impl GuiError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        GuiError { code: code.into(), message: message.into(), details: None }
    }

    pub fn with_details(code: impl Into<String>, message: impl Into<String>, details: Map<String, Value>) -> Self {
        GuiError { code: code.into(), message: message.into(), details: Some(details) }
    }
}

impl fmt::Display for GuiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for GuiError {}
