//! The reviewed list of known mistakes, as `hoi4.reference_context` reports the active ones.
//!
//! Adapted from `activeKnownMistakes` in `src/hoi4_agent_tools/reference/known-mistakes.ts`. The
//! list is `known-mistakes.json`, shipped with the binary and changed only by reviewed edits.

use std::sync::LazyLock;

use serde_json::{Value, json};

static RULES: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let file: Value =
        serde_json::from_str(include_str!("../../../../src/hoi4_agent_tools/reference/known-mistakes.json")).expect("known-mistakes.json is valid JSON");
    file["rules"].as_array().cloned().unwrap_or_default()
});

/// The `{id, title, fix}` of every active rule that applies to `surface` (all of them for `general`).
pub fn active_known_mistakes(surface: Option<&str>) -> Vec<Value> {
    RULES
        .iter()
        .filter(|rule| {
            rule["status"] == "active"
                && match surface {
                    None | Some("general") => true,
                    Some(surface) => rule["surfaces"].as_array().is_some_and(|list| list.iter().any(|entry| entry == surface)),
                }
        })
        .map(|rule| json!({ "id": rule["id"], "title": rule["title"], "fix": rule["fix"] }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_active_rules_for_a_surface_and_all_of_them_for_general() {
        let general = active_known_mistakes(Some("general"));
        let events = active_known_mistakes(Some("event"));
        assert!(!events.is_empty());
        assert!(events.len() <= general.len());
        assert!(events.iter().all(|rule| rule["id"].is_string() && rule["title"].is_string() && rule["fix"].is_string()));
        assert_eq!(active_known_mistakes(None).len(), general.len());
    }
}
