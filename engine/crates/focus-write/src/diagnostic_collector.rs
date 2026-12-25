//! Keeps diagnostics bounded while preserving an explicit deterministic truncation sentinel.
//!
//! Ported from `src/hoi4_agent_tools/core/diagnostic-collector.ts`.

use std::collections::BTreeMap;

use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use serde_json::{Map, Value, json};

pub struct DiagnosticCollector {
    maximum: usize,
    code: String,
    category: Category,
    message: String,
    items: Vec<Diagnostic>,
    dropped: usize,
    dropped_by_severity: BTreeMap<&'static str, usize>,
    dropped_by_code: BTreeMap<String, usize>,
}

fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Error => "error",
        Severity::Blocker => "blocker",
    }
}

impl DiagnosticCollector {
    pub fn new(maximum: usize, code: &str, category: Category, message: &str) -> Self {
        Self {
            maximum,
            code: code.into(),
            category,
            message: message.into(),
            items: Vec::new(),
            dropped: 0,
            dropped_by_severity: BTreeMap::new(),
            dropped_by_code: BTreeMap::new(),
        }
    }

    pub fn push(&mut self, diagnostic: Diagnostic) {
        if self.items.len() < self.maximum.saturating_sub(1) {
            self.items.push(diagnostic);
            return;
        }
        let hard = matches!(diagnostic.severity, Severity::Error | Severity::Blocker);
        let replacement = if hard { self.items.iter().rposition(|d| !matches!(d.severity, Severity::Error | Severity::Blocker)) } else { None };
        match replacement {
            Some(index) => {
                let replaced = std::mem::replace(&mut self.items[index], diagnostic);
                self.record_dropped(&replaced);
            }
            None => self.record_dropped(&diagnostic),
        }
    }

    pub fn push_many(&mut self, diagnostics: impl IntoIterator<Item = Diagnostic>) {
        for diagnostic in diagnostics {
            self.push(diagnostic);
        }
    }

    fn record_dropped(&mut self, diagnostic: &Diagnostic) {
        self.dropped += 1;
        *self.dropped_by_severity.entry(severity_name(diagnostic.severity)).or_insert(0) += 1;
        *self.dropped_by_code.entry(diagnostic.code.clone()).or_insert(0) += 1;
    }

    pub fn values(&self) -> Vec<Diagnostic> {
        if self.dropped == 0 {
            return self.items.clone();
        }
        let hard_dropped = self.dropped_by_severity.get("error").copied().unwrap_or(0) + self.dropped_by_severity.get("blocker").copied().unwrap_or(0) > 0;
        let mut by_severity = Map::new();
        for (key, count) in &self.dropped_by_severity {
            by_severity.insert((*key).to_string(), json!(count));
        }
        let mut by_code = Map::new();
        for (key, count) in &self.dropped_by_code {
            by_code.insert(key.clone(), json!(count));
        }
        let mut sentinel =
            Diagnostic::new(self.code.clone(), if hard_dropped { Severity::Blocker } else { Severity::Info }, self.category, self.message.clone());
        let mut details = Map::new();
        details.insert("retained".into(), json!(self.items.len()));
        details.insert("dropped".into(), json!(self.dropped));
        details.insert("maximum".into(), json!(self.maximum));
        details.insert("droppedBySeverity".into(), Value::Object(by_severity));
        details.insert("droppedByCode".into(), Value::Object(by_code));
        sentinel.details = Some(details);
        let mut all = self.items.clone();
        all.push(sentinel);
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(code: &str, severity: Severity) -> Diagnostic {
        Diagnostic::new(code, severity, Category::Layout, "m")
    }

    #[test]
    fn keeps_everything_under_the_ceiling() {
        let mut collector = DiagnosticCollector::new(3, "TRUNC", Category::Layout, "cut");
        collector.push(note("A", Severity::Warning));
        assert_eq!(collector.values().len(), 1);
    }

    #[test]
    fn an_error_replaces_the_last_soft_item_and_the_sentinel_counts_drops() {
        let mut collector = DiagnosticCollector::new(3, "TRUNC", Category::Layout, "cut");
        collector.push_many([note("A", Severity::Warning), note("B", Severity::Warning), note("C", Severity::Warning), note("E", Severity::Error)]);
        let values = collector.values();
        assert_eq!(values.iter().map(|d| d.code.as_str()).collect::<Vec<_>>(), vec!["A", "E", "TRUNC"]);
        let sentinel = values.last().unwrap();
        assert_eq!(sentinel.severity, Severity::Info);
        let details = sentinel.details.as_ref().unwrap();
        assert_eq!(details["dropped"], json!(2));
        assert_eq!(details["droppedByCode"], json!({ "B": 1, "C": 1 }));
    }
}
