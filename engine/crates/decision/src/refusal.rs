//! The refusal a decision operation answers with.
//!
//! New in the port. The TypeScript service threw `ServiceError(code, message, details)`; the Rust
//! functions return this value instead and the engine operation turns it into the error answer.

use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    pub code: String,
    pub message: String,
    pub details: Option<Map<String, Value>>,
}

impl Refusal {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Refusal { code: code.to_string(), message: message.into(), details: None }
    }

    pub fn with_details(mut self, details: Map<String, Value>) -> Self {
        self.details = Some(details);
        self
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}
