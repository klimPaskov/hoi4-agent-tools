//! Repeated event popups inside `every_*` loops.
//!
//! Ported from `src/hoi4_agent_tools/reference/event-popups.ts` (`eventPopupDefinitions`,
//! `repeatedPopupFindings`) in packet at5-health.

use std::collections::HashMap;
use std::sync::OnceLock;

use hoi4_engine::symbol_index::reader::{Block, Value};
use regex::Regex;

use crate::ast::{assignments, scalar_field};
use crate::jsre;
use crate::player_text::TextFinding;

/// How an event reaches players: hidden events never open a window.
#[derive(Debug, Clone, Copy)]
pub struct EventPopup {
    pub hidden: bool,
    /// `major = yes` shows the event to every country; `fire_only_once` overrides it.
    pub major: bool,
    pub fire_only_once: bool,
}

const EVENT_EFFECTS: [&str; 2] = ["country_event", "news_event"];
pub const EVENT_TYPES: [&str; 5] = ["country_event", "news_event", "state_event", "unit_leader_event", "operative_leader_event"];
const NOT_TAGS: [&str; 4] = ["AND", "NOT", "NOR", "XOR"];

fn fixed_scope() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^(?:root|from(?:\.from)*|prev(?:\.prev)*|global|event_target:.+|var:.+|[A-Z][A-Z0-9]{2})$", false))
}

/// Event definitions of one events file, keyed by id (the last of equal ids wins).
pub fn event_popup_definitions(root: &Block<'_>) -> HashMap<String, EventPopup> {
    let mut definitions = HashMap::new();
    for event in assignments(root) {
        if !EVENT_TYPES.contains(&event.key.value.as_ref()) {
            continue;
        }
        let Value::Block(body) = &event.value else { continue };
        let Some(id) = scalar_field(body, "id") else { continue };
        definitions.insert(
            id.to_string(),
            EventPopup {
                hidden: scalar_field(body, "hidden") == Some("yes"),
                major: scalar_field(body, "major") == Some("yes"),
                fire_only_once: scalar_field(body, "fire_only_once") == Some("yes"),
            },
        );
    }
    definitions
}

/// Visible events fired inside an `every_*` loop that reach the same player once per iteration.
pub fn repeated_popup_findings(root: &Block<'_>, events: &HashMap<String, EventPopup>) -> Vec<TextFinding> {
    let mut findings = Vec::new();
    visit(root, &[], None, events, &mut findings);
    findings
}

fn visit(block: &Block<'_>, loops: &[String], fixed: Option<&str>, events: &HashMap<String, EventPopup>, findings: &mut Vec<TextFinding>) {
    for entry in assignments(block) {
        let key = entry.key.value.as_ref();
        if key == "limit" {
            continue;
        }
        if EVENT_EFFECTS.contains(&key) && !loops.is_empty() {
            let id = match &entry.value {
                Value::Block(body) => scalar_field(body, "id"),
                Value::Scalar(scalar) => Some(scalar.value.as_ref()),
            };
            let definition = id.and_then(|id| events.get(id));
            let Some(definition) = definition else { continue };
            if definition.hidden {
                continue;
            }
            let loop_names = loops.join(" inside ");
            let id = id.unwrap_or("");
            if let Some(fixed) = fixed {
                findings.push(TextFinding {
                    code: "SCRIPT_EVENT_POPUP_REPEATED".into(),
                    command: key.to_string(),
                    offset: entry.key.start,
                    end: entry.end(),
                    message: format!("{id} is sent to {fixed} once per member of {loop_names}, so that player receives one window per iteration; fire it once outside the loop or mark it hidden"),
                    status: None,
                });
            } else if definition.major && !definition.fire_only_once {
                findings.push(TextFinding {
                    code: "SCRIPT_EVENT_POPUP_REPEATED".into(),
                    command: key.to_string(),
                    offset: entry.key.start,
                    end: entry.end(),
                    message: format!("{id} is a major event fired once per member of {loop_names}, so every player receives one window per iteration; fire it once outside the loop"),
                    status: None,
                });
            }
            continue;
        }
        let Value::Block(inner) = &entry.value else { continue };
        if key.starts_with("every_") {
            let mut next = loops.to_vec();
            next.push(key.to_string());
            visit(inner, &next, None, events, findings);
        } else if !loops.is_empty() && !NOT_TAGS.contains(&key) && (fixed_scope().is_match(key) || fixed_scope().is_match(&key.to_lowercase())) {
            visit(inner, loops, Some(key), events, findings);
        } else {
            visit(inner, loops, fixed, events, findings);
        }
    }
}
