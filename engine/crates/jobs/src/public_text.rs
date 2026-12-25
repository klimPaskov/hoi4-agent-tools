//! The public form of a refusal: host paths reduced to their last name, denied detail keys
//! removed, and failure details bounded for a job record.
//!
//! Adapted from `src/hoi4_agent_tools/core/operation-result.ts` (`publicDetailText`,
//! `publicServiceErrorDetails`, `publicDetailValue`) and `src/hoi4_agent_tools/core/job-store.ts`
//! (`boundedJobFailureDetails`, `jobFailureFromError`), commit `b55a8aad`.

use std::sync::OnceLock;

use fancy_regex::Regex;
use hoi4_core::canonical::canonical_json;
use serde_json::{Map, Value, json};

use crate::error::JobError;

/// Largest canonical JSON, in UTF-8 bytes, of the refusal details a failed job keeps.
pub const JOB_FAILURE_DETAILS_MAX_BYTES: usize = 64 * 1024;
const JOB_FAILURE_OMITTED_KEYS_LISTED: usize = 64;
const JOB_FAILURE_MARKER_RESERVE_BYTES: usize = 8 * 1024;
const DETAIL_MAX_DEPTH: usize = 8;
const DETAIL_DEEP_MARKER: &str = "[details omitted: nested too deeply]";

const DENIED_DETAIL_KEYS: [&str; 9] = ["cause", "stack", "stacktrace", "absolutepath", "transactionid", "planhash", "rollbackstatus", "snippet", "sourcetext"];

/// The pattern of `ABSOLUTE_PATH_IN_TEXT`; `fancy-regex` gives the look-behind and backtracking
/// the JavaScript pattern relies on.
const ABSOLUTE_PATH_IN_TEXT: &str = r#"(?<![A-Za-z0-9_.\-/\\~:])(?:file:///?|\\\\\?\\|\\\\|~[\\/]|[A-Za-z]:[\\/]|[\\/])(?=\S)(?:[A-Za-z]:[\\/])?(?:[^\s\\/'"`<>|*?:,;()]+(?: [^\s\\/'"`<>|*?:,;()]+)?[\\/])*[^\s\\/'"`<>|*?:,;()]*"#;

fn path_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(ABSOLUTE_PATH_IN_TEXT).expect("the path pattern compiles"))
}

/// Text with every absolute host path reduced to its last name (or a marker when it has none).
pub fn public_detail_text(value: &str) -> String {
    let pattern = path_pattern();
    let mut out = String::with_capacity(value.len());
    let mut last = 0;
    let mut position = 0;
    while position <= value.len() {
        let Ok(Some(found)) = pattern.find_from_pos(value, position) else { break };
        out.push_str(&value[last..found.start()]);
        let text = found.as_str();
        let name = text.rsplit(['\\', '/']).next().unwrap_or("");
        if name.is_empty() || name.ends_with(':') {
            out.push_str("[host path]");
        } else {
            out.push_str(name);
        }
        last = found.end();
        position = if found.end() > found.start() { found.end() } else { found.end() + value[found.end()..].chars().next().map_or(1, char::len_utf8) };
    }
    out.push_str(&value[last.min(value.len())..]);
    out
}

fn denied(key: &str) -> bool {
    let folded: String = key.to_lowercase().chars().filter(|c| *c != '_' && *c != '-').collect();
    DENIED_DETAIL_KEYS.contains(&folded.as_str())
}

fn public_value(value: &Value, depth: usize) -> Value {
    match value {
        Value::String(text) => Value::String(public_detail_text(text)),
        Value::Array(items) => {
            if depth >= DETAIL_MAX_DEPTH {
                return Value::String(DETAIL_DEEP_MARKER.into());
            }
            Value::Array(items.iter().map(|item| public_value(item, depth + 1)).collect())
        }
        Value::Object(members) => {
            if depth >= DETAIL_MAX_DEPTH {
                return Value::String(DETAIL_DEEP_MARKER.into());
            }
            let mut result = Map::new();
            for (key, member) in members {
                if denied(key) {
                    continue;
                }
                let base = public_detail_text(key);
                let mut name = base.clone();
                let mut suffix = 2;
                while result.contains_key(&name) {
                    name = format!("{base}_{suffix}");
                    suffix += 1;
                }
                result.insert(name, public_value(member, depth + 1));
            }
            Value::Object(result)
        }
        other => other.clone(),
    }
}

const STRUCTURE_KEYS_NUMBER: [&str; 18] = [
    "files",
    "filesLimit",
    "operations",
    "operationsLimit",
    "readDependencies",
    "readDependenciesLimit",
    "artifacts",
    "artifactsLimit",
    "diagnostics",
    "diagnosticsLimit",
    "checks",
    "checksLimit",
    "preExistingDiagnostics",
    "newDiagnostics",
    "requestedWorkBytes",
    "plannedJournalBytes",
    "retainedBytes",
    "maximumBytes",
];

/// The refusal details a tool result may carry for this error: internal write details are reduced
/// to their public limits, and path, stack and transaction fields are dropped. Applying it twice
/// gives the same details.
pub fn public_service_error_details(error: &JobError) -> Map<String, Value> {
    if error.code.starts_with("TRANSACTION_") {
        if !["TRANSACTION_STRUCTURE_LIMIT", "TRANSACTION_JOURNAL_LIMIT"].contains(&error.code.as_str()) {
            return Map::new();
        }
        return error
            .details
            .iter()
            .filter(|(key, value)| match key.as_str() {
                "remedy" | "blockingCodes" => value.as_str().is_some_and(|text| text.chars().count() <= 400),
                "baselineStated" | "baselineMatched" => value.is_boolean(),
                name if STRUCTURE_KEYS_NUMBER.contains(&name) => value.as_u64().is_some_and(|number| number <= 9_007_199_254_740_991),
                _ => false,
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
    }
    match public_value(&Value::Object(error.details.clone()), 0) {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// UTF-8 bytes of the canonical JSON of `value`, or `None` once it exceeds `limit`.
pub fn canonical_byte_length(value: &Value, limit: usize) -> Option<usize> {
    let length = canonical_json(value).len();
    (length <= limit).then_some(length)
}

/// Bounds a refusal's public details for a job record (issue 327): details that fit stay as they
/// are; larger ones become `{ truncated, originalBytes, maximumBytes, omittedKeyCount,
/// omittedKeys, details }`, where `details` keeps whole top-level members in code-unit key order
/// while they fit. Empty details give `None`.
pub fn bounded_job_failure_details(details: &Map<String, Value>) -> Option<Map<String, Value>> {
    if details.is_empty() {
        return None;
    }
    let value = Value::Object(details.clone());
    let original_bytes = canonical_json(&value).len();
    if original_bytes <= JOB_FAILURE_DETAILS_MAX_BYTES {
        return Some(details.clone());
    }
    let mut keys: Vec<&String> = details.keys().collect();
    keys.sort_by(|left, right| hoi4_core::canonical::compare_code_units(left, right));
    let budget = JOB_FAILURE_DETAILS_MAX_BYTES - JOB_FAILURE_MARKER_RESERVE_BYTES;
    let mut kept = Map::new();
    let mut omitted: Vec<String> = Vec::new();
    let mut kept_bytes = 2_usize;
    for key in keys {
        let member = &details[key];
        let separator = usize::from(kept_bytes > 2);
        let entry_bytes =
            canonical_byte_length(member, budget).map(|member_bytes| separator + serde_json::to_string(key).unwrap_or_default().len() + 1 + member_bytes);
        match entry_bytes {
            Some(entry) if kept_bytes + entry <= budget => {
                kept.insert(key.clone(), member.clone());
                kept_bytes += entry;
            }
            _ => omitted.push(key.clone()),
        }
    }
    let marker = |listed: Vec<String>, retained: &Map<String, Value>| {
        json!({
            "truncated": true,
            "originalBytes": original_bytes,
            "maximumBytes": JOB_FAILURE_DETAILS_MAX_BYTES,
            "omittedKeyCount": omitted.len(),
            "omittedKeys": listed,
            "details": retained,
        })
    };
    let listed: Vec<String> = omitted.iter().take(JOB_FAILURE_OMITTED_KEYS_LISTED).cloned().collect();
    for candidate in [marker(listed, &kept), marker(Vec::new(), &kept), marker(Vec::new(), &Map::new())] {
        if canonical_byte_length(&candidate, JOB_FAILURE_DETAILS_MAX_BYTES).is_some() {
            return candidate.as_object().cloned();
        }
    }
    None
}

/// The stored failure of a refusal: its code, message and bounded public details.
pub fn job_failure_from_error(error: &JobError) -> crate::record::JobFailure {
    crate::record::JobFailure {
        code: error.code.clone(),
        message: public_detail_text(&error.message),
        details: bounded_job_failure_details(&public_service_error_details(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details_of(details: Value) -> Map<String, Value> {
        public_service_error_details(&JobError::with_details("SYNTHETIC_REFUSAL", "Refused", details.as_object().unwrap().clone()))
    }

    #[test]
    fn reduces_paths_to_their_last_name() {
        let cases = [
            ("failed C:\\Users\\me\\mod\\a.txt now", "failed a.txt now"),
            ("C:\\Users\\John Smith\\mod\\a.txt", "a.txt"),
            ("\\\\server\\share\\mods\\a.txt", "a.txt"),
            ("\\\\?\\C:\\Users\\me\\a.txt", "a.txt"),
            ("file:///home/me/mods/x.txt", "x.txt"),
            ("file:///C:/Users/me/a.txt", "a.txt"),
            ("read ~/mods/x.txt", "read x.txt"),
            ("open /home/me/mod/events/a.txt: bad", "open a.txt: bad"),
            ("see /home/me/a.txt and events/b.txt for details", "see a.txt and events/b.txt for details"),
            ("failed at /home/me/mod, retry common/x.txt", "failed at mod, retry common/x.txt"),
            ("path=/home/me/a.txt;next=/home/me/b.txt", "path=a.txt;next=b.txt"),
            ("in (/home/me/a.txt) or C:\\Users\\me\\b.txt.", "in (a.txt) or b.txt."),
            ("on/off and a / b and c/d", "on/off and a / b and c/d"),
            ("common/national_focus/x.txt", "common/national_focus/x.txt"),
        ];
        for (text, expected) in cases {
            assert_eq!(public_detail_text(text), expected, "{text}");
            let details = details_of(json!({ "text": text, "list": [text] }));
            assert_eq!(details, json!({ "text": expected, "list": [expected] }).as_object().unwrap().clone());
        }
    }

    #[test]
    fn filters_nested_denied_keys_in_any_spelling_and_is_idempotent() {
        let details = json!({
            "files": ["events/a.txt", "/home/me/mod/events/a.txt"],
            "nested": { "absolutePath": "x", "cause": "secret", "snippet": "source text", "keep": { "stack": "trace", "where": "failed at /home/me/mod/events/a.txt: bad", "count": 2 } },
            "list": [{ "cause": "x", "name": "n" }, [{ "transactionId": "t", "ok": true }]],
            "Cause": "x", "STACK": "x", "absolute_path": "x", "plan-hash": "x", "plan_hash": "x",
            "byPath": { "/home/me/a.txt": 1, "/other/a.txt": 2 },
        });
        let public = details_of(details);
        assert_eq!(
            Value::Object(public.clone()),
            json!({
                "files": ["events/a.txt", "a.txt"],
                "nested": { "keep": { "where": "failed at a.txt: bad", "count": 2 } },
                "list": [{ "name": "n" }, [{ "ok": true }]],
                "byPath": { "a.txt": 1, "a.txt_2": 2 },
            })
        );
        let twice = public_service_error_details(&JobError::with_details("SYNTHETIC_REFUSAL", "Refused", public.clone()));
        assert_eq!(twice, public);
    }

    #[test]
    fn keeps_a_proto_key_as_data_and_marks_deep_values() {
        let value: Value = serde_json::from_str(r#"{"__proto__":{"polluted":1},"nested":{"__proto__":2}}"#).unwrap();
        let details = details_of(value);
        assert_eq!(serde_json::to_string(&details).unwrap(), r#"{"__proto__":{"polluted":1},"nested":{"__proto__":2}}"#);
        let mut deep = json!({ "leaf": true });
        for _ in 0..20 {
            deep = json!({ "inner": deep });
        }
        let details = details_of(json!({ "deep": deep }));
        assert!(serde_json::to_string(&details).unwrap().contains(DETAIL_DEEP_MARKER));
    }

    #[test]
    fn internal_write_refusals_keep_only_their_public_limits() {
        let mut details = Map::new();
        details.insert("files".into(), json!(3));
        details.insert("planHash".into(), json!("x"));
        details.insert("remedy".into(), json!("split it"));
        let limit = public_service_error_details(&JobError::with_details("TRANSACTION_STRUCTURE_LIMIT", "m", details.clone()));
        assert_eq!(Value::Object(limit), json!({ "files": 3, "remedy": "split it" }));
        assert!(public_service_error_details(&JobError::with_details("TRANSACTION_STALE", "m", details)).is_empty());
    }

    #[test]
    fn bounds_oversized_details_to_a_deterministic_marked_shape() {
        let big = "x".repeat(40 * 1024);
        let details = json!({ "a_small": 1, "b_large": big, "c_large": big, "d_small": ["kept"] });
        let map = details.as_object().unwrap().clone();
        let bounded = bounded_job_failure_details(&map).unwrap();
        let original = canonical_json(&details).len();
        assert_eq!(
            Value::Object(bounded.clone()),
            json!({ "truncated": true, "originalBytes": original, "maximumBytes": JOB_FAILURE_DETAILS_MAX_BYTES, "omittedKeyCount": 1, "omittedKeys": ["c_large"], "details": { "a_small": 1, "b_large": big, "d_small": ["kept"] } })
        );
        assert!(canonical_json(&Value::Object(bounded.clone())).len() <= JOB_FAILURE_DETAILS_MAX_BYTES);
        let reordered = json!({ "d_small": ["kept"], "c_large": big, "b_large": big, "a_small": 1 });
        assert_eq!(bounded_job_failure_details(reordered.as_object().unwrap()).unwrap(), bounded);
        let mut many = Map::new();
        many.insert("huge".into(), json!("y".repeat(100 * 1024)));
        for index in 0..200 {
            many.insert(format!("k{index:03}"), json!(big));
        }
        let capped = bounded_job_failure_details(&many).unwrap();
        assert_eq!(capped["omittedKeyCount"], json!(200));
        assert_eq!(capped["omittedKeys"].as_array().unwrap().len(), 64);
        assert!(canonical_json(&Value::Object(capped)).len() <= JOB_FAILURE_DETAILS_MAX_BYTES);
        assert_eq!(bounded_job_failure_details(&Map::new()), None);
    }

    #[test]
    fn the_stored_message_loses_host_paths() {
        let error = JobError::new("SYNTHETIC_REFUSAL", "Cannot read C:\\Users\\me\\mod\\a.txt");
        assert_eq!(job_failure_from_error(&error).message, "Cannot read a.txt");
    }
}
