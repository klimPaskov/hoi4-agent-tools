//! Known mistakes: a reviewed, source-cited list of script errors that the game accepts silently
//! or reports with an unhelpful message.
//!
//! Ported from `src/hoi4_agent_tools/reference/known-mistakes.ts` and its rule list
//! `known-mistakes.json` (which this crate reads at build time) in packet at5-health. Each active
//! rule has a detector that flags the mistake in a checked file.

use std::collections::HashSet;
use std::sync::OnceLock;

use hoi4_engine::symbol_index::reader::{Assignment, Block, Entry, Value};
use regex::Regex;
use serde::Deserialize;

use crate::ast::{assignments, descendants, field, scalar_field, scalar_of};
use crate::jsre;
use crate::player_text::TextFinding;
use crate::util::slice_units;

const RULES_JSON: &str = include_str!("../../../../src/hoi4_agent_tools/reference/known-mistakes.json");

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub status: String,
    pub severity: String,
    pub surfaces: Vec<String>,
    pub title: String,
    pub mistake: String,
    pub symptom: String,
    pub fix: String,
    #[serde(default)]
    pub log_pattern: Option<String>,
}

#[derive(Deserialize)]
struct RuleFile {
    rules: Vec<Rule>,
}

/// The reviewed rule list, read once.
pub fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| serde_json::from_str::<RuleFile>(RULES_JSON).map(|file| file.rules).unwrap_or_default())
}

/// Rules that are applied: resolved rules stay in the file as history only.
pub fn active_known_mistakes() -> impl Iterator<Item = &'static Rule> {
    rules().iter().filter(|rule| rule.status == "active")
}

/// The rule whose logged message `message` is.
pub fn known_mistake_for_log_message(message: &str) -> Option<&'static Rule> {
    static PATTERNS: OnceLock<Vec<(usize, Regex)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        rules()
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.status == "active")
            .filter_map(|(i, rule)| rule.log_pattern.as_deref().and_then(|p| jsre::compile(p, true).ok()).map(|re| (i, re)))
            .collect()
    });
    patterns.iter().find(|(_, re)| re.is_match(message)).map(|(i, _)| &rules()[*i])
}

/// What a detector may read besides the checked file.
#[derive(Debug, Default)]
pub struct KnownMistakeContext {
    /// Every namespace declared with `add_namespace` in any active events file.
    pub event_namespaces: HashSet<String>,
    /// Names of the scripted effects and triggers the mod (or a dependency) defines.
    pub mod_scripted_helpers: HashSet<String>,
}

struct Hit<'b, 'a> {
    node: &'b Assignment<'a>,
    message: Option<String>,
}

fn hit<'b, 'a>(node: &'b Assignment<'a>) -> Hit<'b, 'a> {
    Hit { node, message: None }
}

const EVENT_KEYS: [&str; 5] = ["country_event", "news_event", "state_event", "unit_leader_event", "operative_leader_event"];

struct EventDef<'b, 'a> {
    node: &'b Assignment<'a>,
    body: &'b Block<'a>,
    id: Option<&'b str>,
}

fn events_of<'b, 'a>(root: &'b Block<'a>) -> Vec<EventDef<'b, 'a>> {
    assignments(root)
        .filter(|node| EVENT_KEYS.contains(&node.key.value.as_ref()))
        .filter_map(|node| match &node.value {
            Value::Block(body) => Some(EventDef { node, body, id: scalar_field(body, "id") }),
            Value::Scalar(_) => None,
        })
        .collect()
}

fn js_number(text: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| jsre::must(r"^-?\d+(?:\.\d+)?$", false));
    re.is_match(text).then(|| text.parse().ok()).flatten()
}

/// `days` of a `mean_time_to_happen` block when it is a plain number.
fn base_mean_days(timer: &Assignment<'_>) -> Option<f64> {
    let Value::Block(body) = &timer.value else { return None };
    let unit = |value: Option<&str>, factor: f64| -> Option<f64> {
        match value {
            None => Some(0.0),
            Some(text) => js_number(text).map(|n| n * factor),
        }
    };
    let parts = [unit(scalar_field(body, "days"), 1.0), unit(scalar_field(body, "months"), 30.0), unit(scalar_field(body, "years"), 365.0)];
    let mut total = 0.0;
    for part in parts {
        total += part?;
    }
    Some(total)
}

/// Days from a `Y.M.D` or `Y.M.D.H` date, ignoring leap days as the game does.
fn day_number(date: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| jsre::must(r"^(\d{1,4})\.(\d{1,2})\.(\d{1,2})(?:\.\d{1,2})?$", false));
    let caps = re.captures(date)?;
    const MONTH_DAYS: [f64; 12] = [0.0, 31.0, 59.0, 90.0, 120.0, 151.0, 181.0, 212.0, 243.0, 273.0, 304.0, 334.0];
    let year: f64 = caps[1].parse().ok()?;
    let month: usize = caps[2].parse().ok()?;
    let day: f64 = caps[3].parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    Some(year * 365.0 + MONTH_DAYS[month - 1] + day)
}

/// Date bounds directly inside a trigger block, with `OR`/`NOT` branches left out.
fn date_bounds(trigger: &Block<'_>, text: &str) -> (Option<f64>, Option<f64>) {
    let (mut lower, mut upper): (Option<f64>, Option<f64>) = (None, None);
    for entry in assignments(trigger) {
        if entry.key.value != "date" {
            continue;
        }
        let Some(value) = scalar_of(entry) else { continue };
        let Some(day) = day_number(value) else { continue };
        let operator = text.get(entry.operator.0 as usize..entry.operator.1 as usize).unwrap_or("");
        if operator == ">" || operator == ">=" {
            lower = Some(lower.map_or(day, |current| current.max(day)));
        } else if operator == "<" || operator == "<=" {
            upper = Some(upper.map_or(day, |current| current.min(day)));
        }
    }
    (lower, upper)
}

const TRIGGER_CHECK_DAYS: f64 = 20.0;

/// Unquoted `$NAME$` placeholders in a definition's keys and values (quoted text is localisation).
fn placeholders_of(definition: &Assignment<'_>) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| jsre::must(r"\$[A-Za-z_]\w*\$", false));
    let mut names: Vec<String> = Vec::new();
    let mut scan = |quoted: bool, value: &str| {
        if quoted {
            return;
        }
        for found in re.find_iter(value) {
            if !names.iter().any(|n| n == found.as_str()) {
                names.push(found.as_str().to_string());
            }
        }
    };
    let mut nodes: Vec<&Assignment<'_>> = vec![definition];
    if let Value::Block(block) = &definition.value {
        nodes.extend(descendants(block));
    }
    for node in nodes {
        scan(node.key.quoted, &node.key.value);
        if let Value::Scalar(value) = &node.value {
            scan(value.quoted, &value.value);
        }
    }
    names
}

fn detect<'b, 'a>(id: &str, root: &'b Block<'a>, text: &str, family: &str, context: &KnownMistakeContext) -> Vec<Hit<'b, 'a>> {
    match id {
        "event_triggered_only_with_mtth" => events_of(root)
            .into_iter()
            .filter_map(|event| {
                let timer = field(event.body, "mean_time_to_happen")?;
                (scalar_field(event.body, "is_triggered_only") == Some("yes")).then(|| hit(timer))
            })
            .collect(),
        "event_fires_every_day" => events_of(root)
            .into_iter()
            .filter_map(|event| {
                if scalar_field(event.body, "is_triggered_only") == Some("yes") || scalar_field(event.body, "fire_only_once") == Some("yes") {
                    return None;
                }
                match field(event.body, "mean_time_to_happen") {
                    None => Some(hit(event.node)),
                    Some(timer) => base_mean_days(timer).filter(|days| *days <= 1.0).map(|_| hit(timer)),
                }
            })
            .collect(),
        "news_event_not_major" => events_of(root)
            .into_iter()
            .filter_map(|event| {
                if event.node.key.value != "news_event" {
                    return None;
                }
                if scalar_field(event.body, "major") != Some("yes") {
                    return Some(hit(event.node));
                }
                let once = field(event.body, "fire_only_once")?;
                (scalar_field(event.body, "fire_only_once") == Some("yes")).then(|| hit(once))
            })
            .collect(),
        "event_date_window_too_tight" => events_of(root)
            .into_iter()
            .filter_map(|event| {
                if scalar_field(event.body, "is_triggered_only") == Some("yes") {
                    return None;
                }
                let trigger = field(event.body, "trigger")?;
                let Value::Block(block) = &trigger.value else { return None };
                let (lower, upper) = date_bounds(block, text);
                match (lower, upper) {
                    (Some(lower), Some(upper)) if upper - lower < TRIGGER_CHECK_DAYS => Some(hit(trigger)),
                    _ => None,
                }
            })
            .collect(),
        "event_namespace_missing" => {
            // Namespaces match in any letter case.
            let mut declared: HashSet<String> = context.event_namespaces.iter().map(|n| n.to_lowercase()).collect();
            for node in assignments(root) {
                if node.key.value == "add_namespace" {
                    if let Some(value) = scalar_of(node) {
                        declared.insert(value.to_lowercase());
                    }
                }
            }
            events_of(root)
                .into_iter()
                .filter_map(|event| {
                    let id_node = field(event.body, "id")?;
                    let id = event.id?;
                    let dot = id.rfind('.')?;
                    if dot < 1 {
                        return None;
                    }
                    let namespace = &id[..dot];
                    (!declared.contains(&namespace.to_lowercase())).then(|| Hit {
                        node: id_node,
                        message: Some(format!("{id} uses namespace {namespace}, which no events file declares with add_namespace")),
                    })
                })
                .collect()
        }
        "event_numeric_id_invalid" => events_of(root)
            .into_iter()
            .filter_map(|event| {
                let id_node = field(event.body, "id")?;
                let id = event.id?;
                let dot = id.rfind('.')?;
                if dot < 1 {
                    return None;
                }
                let number = &id[dot + 1..];
                // A text suffix loads: vanilla ships BBA_italy_missiolinis.02_north and its siblings.
                if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) || number.parse::<f64>().unwrap_or(0.0) < 100_000.0 {
                    return None;
                }
                Some(Hit { node: id_node, message: Some(format!("{id} ends in {number}, which reaches the next namespace (the limit is 99999)")) })
            })
            .collect(),
        "temp_variable_scope_prefix" => temp_variable_scope_prefix(root),
        "scripted_arguments" => scripted_arguments(root, family, context),
        "timed_flag_without_value" => timed_flag_without_value(root),
        _ => Vec::new(),
    }
}

fn setters() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^(?:set|add_to|subtract_from|multiply|divide|modulo|round|clamp|set_to_random|clear)_(temp_)?variable$", false))
}

fn temp_variable_scope_prefix<'b, 'a>(root: &'b Block<'a>) -> Vec<Hit<'b, 'a>> {
    #[derive(Default)]
    struct State<'b, 'a> {
        temporary: HashSet<String>,
        regular: HashSet<String>,
        names: Vec<(&'b Assignment<'a>, String)>,
    }
    fn visit<'b, 'a>(block: &'b Block<'a>, state: &mut State<'b, 'a>) {
        for entry in &block.entries {
            match entry {
                Entry::Block(inner) => visit(inner, state),
                Entry::Scalar(_) => {}
                Entry::Assignment(entry) => {
                    let setter = setters().captures(&entry.key.value);
                    let temp = setter.as_ref().is_some_and(|caps| caps.get(1).is_some());
                    let mut record = |name: &str| {
                        if temp {
                            state.temporary.insert(name.to_string())
                        } else {
                            state.regular.insert(name.to_string())
                        };
                    };
                    match (&setter, &entry.value) {
                        (Some(_), Value::Block(body)) => {
                            for child in assignments(body) {
                                if child.key.value == "var" && scalar_of(child).is_some() {
                                    record(scalar_of(child).unwrap_or(""));
                                } else if !matches!(child.key.value.as_ref(), "value" | "tooltip" | "min" | "max" | "integer") {
                                    record(child.key.value.as_ref());
                                }
                            }
                        }
                        (Some(_), Value::Scalar(value)) => record(&value.value),
                        _ => {}
                    }
                    if let Value::Scalar(value) = &entry.value {
                        if value.value.contains('.') {
                            state.names.push((entry, value.value.to_string()));
                        }
                    }
                    if let Value::Block(inner) = &entry.value {
                        visit(inner, state);
                    }
                }
            }
        }
    }
    let mut state = State { temporary: HashSet::new(), regular: HashSet::new(), names: Vec::new() };
    visit(root, &mut state);
    static SCOPED: OnceLock<Regex> = OnceLock::new();
    let scoped = SCOPED.get_or_init(|| jsre::must(r"^(?:[A-Za-z_][\w]*|[a-z_]+:[\w]+)(?:\.[A-Za-z_][\w]*)+$", false));
    let mut found = Vec::new();
    for (node, token) in &state.names {
        let name = &token[token.rfind('.').map_or(0, |dot| dot + 1)..];
        // `constant:category.key` reads a script constant, not a scoped variable.
        if token.starts_with("constant:") {
            continue;
        }
        if !state.temporary.contains(name) || state.regular.contains(name) {
            continue;
        }
        if !scoped.is_match(token) {
            continue;
        }
        found.push(Hit {
            node,
            message: Some(format!("{token} reads the temporary variable {name} through a scope; temporary variables are unscoped, so read {name} directly")),
        });
    }
    found
}

fn scripted_arguments<'b, 'a>(root: &'b Block<'a>, family: &str, context: &KnownMistakeContext) -> Vec<Hit<'b, 'a>> {
    let mut found = Vec::new();
    let definitions = family == "scripted_effects" || family == "scripted_triggers";
    let top: Vec<&Assignment<'a>> = if definitions { assignments(root).collect() } else { Vec::new() };
    for helper in &top {
        let names = placeholders_of(helper);
        if !names.is_empty() {
            found.push(Hit {
                node: helper,
                message: Some(format!("{} uses {}, but scripted effects and triggers take no arguments", helper.key.value, names.join(", "))),
            });
        }
    }
    if context.mod_scripted_helpers.is_empty() {
        return found;
    }
    // In a decisions file each decision is defined by its name inside its category, so a decision
    // named like a scripted effect is a definition, not a call of it with a block.
    let decisions: Vec<&Assignment<'a>> = if family == "decisions" {
        assignments(root)
            .filter_map(|category| match &category.value {
                Value::Block(body) => Some(assignments(body)),
                Value::Scalar(_) => None,
            })
            .flatten()
            .collect()
    } else {
        Vec::new()
    };
    for call in descendants(root) {
        if !top.iter().chain(&decisions).any(|t| std::ptr::eq(*t, call))
            && matches!(call.value, Value::Block(_))
            && context.mod_scripted_helpers.contains(call.key.value.as_ref())
        {
            found.push(Hit {
                node: call,
                message: Some(format!("{} is called with a block, but a scripted effect or trigger takes no arguments", call.key.value)),
            });
        }
    }
    found
}

/// Only the three commands that were tried in the game. Character and other flags are not known.
fn timed_flag_without_value<'b, 'a>(root: &'b Block<'a>) -> Vec<Hit<'b, 'a>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let flag_setter = RE.get_or_init(|| jsre::must(r"^set_(country|state|global)_flag$", true));
    descendants(root)
        .into_iter()
        .filter_map(|node| {
            let Value::Block(body) = &node.value else { return None };
            if !flag_setter.is_match(&node.key.value) || field(body, "days").is_none() || field(body, "value").is_some() {
                return None;
            }
            let flag = scalar_field(body, "flag").unwrap_or("the flag");
            Some(Hit { node, message: Some(format!("{} sets {flag} with days but without a value", node.key.value)) })
        })
        .collect()
}

/// The families each rule's detector runs in; `None` is any family.
fn rule_families(id: &str) -> Option<Option<&'static [&'static str]>> {
    Some(match id {
        "event_triggered_only_with_mtth"
        | "event_fires_every_day"
        | "news_event_not_major"
        | "event_date_window_too_tight"
        | "event_namespace_missing"
        | "event_numeric_id_invalid" => Some(&["events"]),
        "temp_variable_scope_prefix" | "timed_flag_without_value" => None,
        "scripted_arguments" => Some(&["events", "decisions", "national_focus", "on_actions", "scripted_effects", "scripted_triggers"]),
        _ => return None,
    })
}

/// A finding with the rule that produced it.
#[derive(Debug, Clone)]
pub struct KnownMistakeFinding {
    pub finding: TextFinding,
    pub rule: &'static Rule,
}

/// Flags the known mistakes in one checked file. Resolved rules are not applied.
pub fn known_mistake_findings(family: &str, root: &Block<'_>, text: &str, context: &KnownMistakeContext) -> Vec<KnownMistakeFinding> {
    let mut findings = Vec::new();
    for rule in active_known_mistakes() {
        let Some(families) = rule_families(&rule.id) else { continue };
        if let Some(families) = families {
            if !families.contains(&family) {
                continue;
            }
        }
        for found in detect(&rule.id, root, text, family, context) {
            let message = format!("{}. {} Fix: {}", found.message.as_deref().unwrap_or(&rule.title), rule.symptom, rule.fix);
            findings.push(KnownMistakeFinding {
                finding: TextFinding {
                    code: format!("KNOWN_MISTAKE_{}", rule.id.to_uppercase()),
                    command: found.node.key.value.to_string(),
                    offset: found.node.key.start,
                    end: found.node.end(),
                    message: slice_units(&message, 500),
                    status: None,
                },
                rule,
            });
        }
    }
    findings
}

/// The rule ids that have a detector.
pub fn detector_ids() -> Vec<&'static str> {
    rules().iter().map(|rule| rule.id.as_str()).filter(|id| rule_families(id).is_some()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::parse_text;

    fn found(family: &str, source: &str, namespaces: &[&str], helpers: &[&str]) -> Vec<KnownMistakeFinding> {
        let text = parse_text(source);
        let document = text.parse();
        let context = KnownMistakeContext {
            event_namespaces: namespaces.iter().map(|n| (*n).to_string()).collect(),
            mod_scripted_helpers: helpers.iter().map(|n| (*n).to_string()).collect(),
        };
        known_mistake_findings(family, &document.root, &text.text, &context)
    }

    fn codes(family: &str, source: &str, namespaces: &[&str]) -> Vec<String> {
        found(family, source, namespaces, &[]).into_iter().map(|f| f.finding.code.replace("KNOWN_MISTAKE_", "")).collect()
    }

    #[test]
    fn the_rule_file_loads_with_a_detector_for_every_active_rule() {
        assert_eq!(rules().len(), 9);
        for rule in active_known_mistakes() {
            assert!(rule_families(&rule.id).is_some(), "{}", rule.id);
        }
    }

    #[test]
    fn log_messages_name_their_rule() {
        assert_eq!(known_mistake_for_log_message("Event is triggered only, but does not have a 1 base-factor.").unwrap().id, "event_triggered_only_with_mtth");
        assert_eq!(known_mistake_for_log_message("Malformed token: my_event.12, near line 4").unwrap().id, "event_namespace_missing");
        assert!(known_mistake_for_log_message("Unrelated engine message").is_none());
    }

    #[test]
    fn a_timer_on_a_triggered_only_event_and_daily_events() {
        let broken = "add_namespace = a\ncountry_event = { id = a.1 is_triggered_only = yes mean_time_to_happen = { days = 5 } }\n";
        assert_eq!(codes("events", broken, &[]), ["EVENT_TRIGGERED_ONLY_WITH_MTTH"]);
        let fixed =
            "add_namespace = a\ncountry_event = { id = a.1 mean_time_to_happen = { days = 5 } }\ncountry_event = { id = a.2 is_triggered_only = yes }\n";
        assert!(codes("events", fixed, &[]).is_empty());
        let daily = "add_namespace = a\ncountry_event = { id = a.1 trigger = { always = yes } }\ncountry_event = { id = a.2 mean_time_to_happen = { days = 1 } }\ncountry_event = { id = a.3 mean_time_to_happen = { days = 90 } }\ncountry_event = { id = a.4 fire_only_once = yes }\ncountry_event = { id = a.5 is_triggered_only = yes }\ncountry_event = { id = a.6 mean_time_to_happen = { months = 2 } }\n";
        assert_eq!(codes("events", daily, &[]), ["EVENT_FIRES_EVERY_DAY", "EVENT_FIRES_EVERY_DAY"]);
    }

    #[test]
    fn news_events_and_tight_date_windows() {
        let news = "add_namespace = a\nnews_event = { id = a.1 is_triggered_only = yes }\nnews_event = { id = a.2 is_triggered_only = yes major = yes fire_only_once = yes }\nnews_event = { id = a.3 is_triggered_only = yes major = yes }\ncountry_event = { id = a.4 is_triggered_only = yes }\n";
        assert_eq!(codes("events", news, &[]), ["NEWS_EVENT_NOT_MAJOR", "NEWS_EVENT_NOT_MAJOR"]);
        let tight = "add_namespace = a\ncountry_event = { id = a.1 trigger = { date > 1936.1.1 date < 1936.1.3 } mean_time_to_happen = { days = 3 } }\n";
        assert_eq!(codes("events", tight, &[]), ["EVENT_DATE_WINDOW_TOO_TIGHT"]);
        assert!(codes("events", &tight.replace("1936.1.3", "1936.3.1"), &[]).is_empty());
    }

    #[test]
    fn namespaces_and_event_numbers() {
        let source = "country_event = { id = other.1 is_triggered_only = yes }\n";
        assert_eq!(codes("events", source, &[]), ["EVENT_NAMESPACE_MISSING"]);
        assert!(codes("events", source, &["OTHER"]).is_empty());
        assert!(codes("events", "add_namespace = a.b\ncountry_event = { id = a.b.7 is_triggered_only = yes }\n", &[]).is_empty());
        let numbers = "add_namespace = a\ncountry_event = { id = a.abc is_triggered_only = yes }\ncountry_event = { id = a.02_north is_triggered_only = yes }\ncountry_event = { id = a.100000 is_triggered_only = yes }\ncountry_event = { id = a.99999 is_triggered_only = yes }\n";
        assert_eq!(codes("events", numbers, &[]), ["EVENT_NUMERIC_ID_INVALID"]);
    }

    #[test]
    fn a_scope_prefix_on_a_variable_that_is_only_temporary() {
        let source = "a_effect = {\n set_temp_variable = { amount = 5 }\n set_variable = { stored = 1 }\n ROOT = {\n add_to_variable = { stored = ROOT.amount }\n add_to_variable = { stored = ROOT.stored }\n add_to_variable = { stored = amount }\n add_to_variable = { stored = 0.5 }\n }\n}\n";
        let findings = found("scripted_effects", source, &[], &[]);
        assert_eq!(findings.len(), 1);
        assert!(findings[0].finding.message.contains("ROOT.amount"));
        for quiet in [
            "a = { set_temp_variable = { event_id = 1 } b = { c = constant:random_identity.event_id } }\n",
            "a = { set_temp_variable = { n = 1 } set_variable = { n = 1 } b = { c = ROOT.n } }\n",
        ] {
            assert!(codes("scripted_effects", quiet, &[]).is_empty(), "{quiet}");
        }
    }

    #[test]
    fn helper_arguments_and_block_calls_of_mod_helpers_only() {
        let run = |family: &str, source: &str, helpers: &[&str]| {
            found(family, source, &[], helpers).into_iter().filter(|f| f.rule.id == "scripted_arguments").count()
        };
        let helpers: &[&str] = &["kb_add"];
        assert_eq!(run("scripted_effects", "kb_add = {\n add_to_variable = { kb_var = $AMOUNT$ }\n}\n", helpers), 1);
        assert_eq!(run("scripted_triggers", "kb_t = { check_variable = { v > $LIMIT$ } }\n", helpers), 1);
        assert_eq!(run("scripted_effects", "kb_add = { add_to_variable = { kb_var = amount } }\n", helpers), 0);
        assert_eq!(run("scripted_effects", "kb_x = { custom_effect_tooltip = \"$X$\" }\n", helpers), 0);
        assert_eq!(run("events", "country_event = { id = a.1 title = $X$ }\n", helpers), 0);
        let call = "country_event = { id = a.1 immediate = { kb_add = { AMOUNT = 12 } } }\n";
        assert_eq!(run("events", call, helpers), 1);
        assert_eq!(run("events", &call.replace("{ AMOUNT = 12 }", "yes"), helpers), 0);
        assert_eq!(run("events", call, &[]), 0);
        assert_eq!(run("decisions", "kb_category = {\n kb_add = { icon = generic cost = 10 complete_effect = { kb_add = yes } }\n}\n", helpers), 0);
        assert_eq!(run("decisions", "kb_category = { kb_other = { complete_effect = { kb_add = { A = 1 } } } }\n", helpers), 1);
    }

    #[test]
    fn a_timed_flag_without_a_value() {
        let run = |line: &str| {
            let source = format!("country_event = {{ id = a.1 immediate = {{ {line} }} }}\n");
            found("events", &source, &["a"], &[]).into_iter().filter(|f| f.rule.id == "timed_flag_without_value").collect::<Vec<_>>()
        };
        for kind in ["country", "state", "global"] {
            let findings = run(&format!("set_{kind}_flag = {{ flag = kb_ready days = 30 }}"));
            assert!(findings[0].finding.message.contains("kb_ready") && findings[0].finding.message.contains("value = 1"));
            assert_eq!(findings[0].rule.severity, "error");
            assert!(run(&format!("set_{kind}_flag = {{ flag = kb_ready days = 30 value = 1 }}")).is_empty());
        }
        for quiet in ["set_country_flag = kb_ready", "set_country_flag = { flag = kb_ready value = 2 }", "set_character_flag = { flag = kb_ready days = 30 }"] {
            assert!(run(quiet).is_empty(), "{quiet}");
        }
    }
}
