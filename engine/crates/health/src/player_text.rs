//! Player-facing text checks of events, decisions and focuses.
//!
//! Ported from `src/hoi4_agent_tools/reference/player-text.ts` (`playerTextFindings`) in packet
//! at5-health. The one lookahead of the TypeScript source (`[(?!\?)...]`) is written by hand.

use std::collections::HashMap;

use hoi4_engine::symbol_index::reader::{Assignment, Block};
use regex::Regex;

use crate::ast::{assignments, block_of, scalar_of};
use crate::jsre;
use crate::util::slice_units;

/// One localisation entry as the game resolves it: the last loaded definition of the key.
#[derive(Debug, Clone)]
pub struct LocalisedText {
    pub value: String,
    pub path: String,
    pub line: u32,
}

/// Player-facing text of a mod file, with the localisation and scripted localisation it reads.
#[derive(Debug, Default)]
pub struct PlayerTextContext {
    pub localisation: HashMap<String, LocalisedText>,
    /// `defined_text` names mapped to the localisation keys of their branches.
    pub scripted_localisation: HashMap<String, Vec<String>>,
}

/// A finding of one of the script checks, at a node's byte span of the decoded text.
#[derive(Debug, Clone)]
pub struct TextFinding {
    pub code: String,
    pub command: String,
    pub offset: u32,
    pub end: u32,
    pub message: String,
    /// `error` or `warning` where the check decides; `None` leaves it to the caller.
    pub status: Option<&'static str>,
}

const FLAG_TRIGGERS: [&str; 3] = ["has_country_flag", "has_global_flag", "has_state_flag"];
const COLOUR_CODE: char = '\u{a7}';

fn implementation_wording() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| jsre::must(r"\b(?:TODO|FIXME|TBD|hard-?coded|newly added|(?:has been|was|been) reworked|placeholder)\b", true))
}

fn report_picture() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^GFX_report_event", true))
}

fn flag_name() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^[A-Za-z0-9_]+$", false))
}

/// `/\[(?!\?)([A-Za-z0-9_.:]+)\]/gu`: the names of the `[...]` tokens that do not start with `?`.
fn bracket_names(value: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'[' || bytes.get(i + 1) == Some(&b'?') {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'.' | b':')) {
            j += 1;
        }
        if j > start && bytes.get(j) == Some(&b']') {
            names.push(&value[start..j]);
            i = j + 1;
        } else {
            i += 1;
        }
    }
    names
}

/// Scripted localisation names a text calls, such as `GetStatus` in `[ROOT.GetStatus]`.
fn scripted_tokens<'a>(value: &'a str, context: &PlayerTextContext) -> Vec<&'a str> {
    bracket_names(value)
        .into_iter()
        .filter_map(|token| {
            let name = &token[token.rfind('.').map_or(0, |dot| dot + 1)..];
            context.scripted_localisation.contains_key(name).then_some(name)
        })
        .collect()
}

/// Localisation keys an event, decision or focus text field names: `key` or `{ text = key }`.
fn text_keys<'b, 'a>(entry: &'b Assignment<'a>) -> Vec<(String, &'b Assignment<'a>)> {
    if let Some(scalar) = scalar_of(entry) {
        return vec![(scalar.to_string(), entry)];
    }
    match block_of(entry) {
        Some(block) => {
            assignments(block).filter(|child| child.key.value == "text").filter_map(|child| scalar_of(child).map(|key| (key.to_string(), child))).collect()
        }
        None => Vec::new(),
    }
}

struct Collector {
    findings: Vec<TextFinding>,
}

impl Collector {
    fn add(&mut self, node: &Assignment<'_>, code: &str, message: String) {
        self.findings.push(TextFinding {
            code: code.to_string(),
            command: node.key.value.to_string(),
            offset: node.key.start,
            end: node.end(),
            message: slice_units(&message, 500),
            status: None,
        });
    }

    fn check_text(&mut self, context: &PlayerTextContext, key: &str, node: &Assignment<'_>, colour_free: bool) {
        let Some(text) = context.localisation.get(key) else { return };
        let where_ = |t: &LocalisedText| format!("{}:{}", t.path, t.line);
        if let Some(found) = implementation_wording().find(&text.value) {
            self.add(
                node,
                "SCRIPT_TEXT_IMPLEMENTATION_WORDING",
                format!("{key} ({}) describes development rather than the game: \"{}\"", where_(text), found.as_str()),
            );
        }
        if !colour_free {
            return;
        }
        if text.value.contains(COLOUR_CODE) {
            self.add(node, "SCRIPT_NEWS_TEXT_COLOUR_CODE", format!("{key} ({}) uses a colour code in news or report event text", where_(text)));
            return;
        }
        for name in scripted_tokens(&text.value, context) {
            for branch_key in context.scripted_localisation.get(name).map_or(&[][..], Vec::as_slice) {
                if let Some(branch) = context.localisation.get(branch_key) {
                    if branch.value.contains(COLOUR_CODE) {
                        self.add(
                            node,
                            "SCRIPT_NEWS_TEXT_COLOUR_CODE",
                            format!(
                                "{key} ({}) shows [{name}], whose branch {branch_key} ({}) uses a colour code in news or report event text",
                                where_(text),
                                where_(branch)
                            ),
                        );
                        return;
                    }
                }
            }
        }
    }
}

/// Player-facing text problems in an event, decision or focus file. News and report events carry
/// no colour codes, directly or through scripted localisation; shown text has no development
/// wording; and a flag trigger listed in a requirement tooltip has a localisation key.
pub fn player_text_findings(family: &str, root: &Block<'_>, context: &PlayerTextContext) -> Vec<TextFinding> {
    let mut out = Collector { findings: Vec::new() };
    if family == "events" {
        for event in assignments(root) {
            let Some(body) = block_of(event) else { continue };
            if !event.key.value.ends_with("_event") {
                continue;
            }
            let picture = assignments(body).find(|field| field.key.value == "picture");
            let colour_free = event.key.value == "news_event" || report_picture().is_match(picture.and_then(scalar_of).unwrap_or(""));
            for field in assignments(body) {
                match field.key.value.as_ref() {
                    "title" | "desc" => {
                        for (key, node) in text_keys(field) {
                            out.check_text(context, &key, node, colour_free);
                        }
                    }
                    "option" => {
                        let empty = Block::default();
                        let inner = block_of(field).unwrap_or(&empty);
                        for name in assignments(inner) {
                            if name.key.value == "name" {
                                if let Some(value) = scalar_of(name) {
                                    out.check_text(context, value, name, colour_free);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        return out.findings;
    }
    let requirement_blocks: &[&str] = match family {
        "decisions" => &["available"],
        "national_focus" => &["available", "bypass"],
        _ => return out.findings,
    };
    fn visit_trigger(out: &mut Collector, context: &PlayerTextContext, block: &Block<'_>) {
        for entry in assignments(block) {
            let key = entry.key.value.as_ref();
            if key == "hidden_trigger" || key == "custom_trigger_tooltip" {
                continue;
            }
            if FLAG_TRIGGERS.contains(&key) {
                let flag = scalar_of(entry).map(str::to_string).or_else(|| {
                    block_of(entry).and_then(|b| {
                        assignments(b).filter(|child| child.key.value == "flag").map(|child| scalar_of(child).map(str::to_string)).next().flatten()
                    })
                });
                if let Some(flag) = flag {
                    if flag_name().is_match(&flag) && !context.localisation.contains_key(&flag) {
                        out.add(
                            entry,
                            "SCRIPT_FLAG_TOOLTIP_UNLOCALISED",
                            format!("{flag} has no localisation key, so the requirement tooltip shows the raw flag name; localise it or wrap the check in hidden_trigger with a custom_trigger_tooltip"),
                        );
                    }
                }
                continue;
            }
            if let Some(child) = block_of(entry) {
                visit_trigger(out, context, child);
            }
        }
    }
    let visit_definition = |out: &mut Collector, definition: &Assignment<'_>, id: Option<&str>| {
        let Some(body) = block_of(definition) else { return };
        if let Some(id) = id {
            out.check_text(context, id, definition, false);
            out.check_text(context, &format!("{id}_desc"), definition, false);
        }
        for field in assignments(body) {
            if let Some(block) = block_of(field) {
                if requirement_blocks.contains(&field.key.value.as_ref()) {
                    visit_trigger(out, context, block);
                }
            }
        }
    };
    let empty = Block::default();
    if family == "decisions" {
        for category in assignments(root) {
            for decision in assignments(block_of(category).unwrap_or(&empty)) {
                visit_definition(&mut out, decision, Some(decision.key.value.as_ref()));
            }
        }
    } else {
        for entry in assignments(root) {
            let focuses: Vec<&Assignment<'_>> = match entry.key.value.as_ref() {
                "shared_focus" => vec![entry],
                "focus_tree" => assignments(block_of(entry).unwrap_or(&empty)).filter(|child| child.key.value == "focus").collect(),
                _ => Vec::new(),
            };
            for focus in focuses {
                let id = assignments(block_of(focus).unwrap_or(&empty)).find(|child| child.key.value == "id");
                visit_definition(&mut out, focus, id.and_then(scalar_of));
            }
        }
    }
    out.findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::parse_text;

    fn context(entries: &[(&str, &str)]) -> PlayerTextContext {
        let mut context = PlayerTextContext::default();
        for (key, value) in entries {
            context.localisation.insert(key.to_string(), LocalisedText { value: value.to_string(), path: "localisation/a_l_english.yml".into(), line: 3 });
        }
        context
    }

    #[test]
    fn news_text_with_a_colour_code_is_flagged() {
        let source = parse_text("news_event = { id = n.1 title = n.1.t }");
        let document = source.parse();
        let found = player_text_findings("events", &document.root, &context(&[("n.1.t", "\u{a7}RHeadline\u{a7}!")]));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].code, "SCRIPT_NEWS_TEXT_COLOUR_CODE");
    }

    #[test]
    fn brackets_skip_question_tokens() {
        assert_eq!(bracket_names("[?x] [ROOT.GetName] [a:b]"), ["ROOT.GetName", "a:b"]);
    }
}
