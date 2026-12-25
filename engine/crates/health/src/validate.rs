//! `hoi4.script_validate`: effects and triggers checked against the installed game's
//! documentation, in a snippet, a mod file or the whole mod's closure.
//!
//! Ported from `src/hoi4_agent_tools/reference/script-validation.ts` (`validateScript`,
//! `scriptRoots`), `reference/closure.ts` and the `validateScript` handler and post-processing of
//! `reference/operations.ts` in packet at5-health.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use hoi4_engine::symbol_index::reader::{Assignment, Block, Entry, Value as Node, is_js_space};
use hoi4_engine::symbol_index::records::Positions;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::ast::{SourceText, assignments, block_of};
use crate::check::EngineFinding;
use crate::context::{Derived, FileRef, IdentifierKind, scan_for};
use crate::docs::{Inventory, inventory};
use crate::hse::{self, Scopes};
use crate::idea_keys::idea_key_findings;
use crate::jsre;
use crate::known_mistakes::{KnownMistakeContext, known_mistake_findings};
use crate::patterns::default_patterns;
use crate::player_text::{TextFinding, player_text_findings};
use crate::popups::repeated_popup_findings;
use crate::rules::{needs_rules, rule_findings};
use crate::util::{edit_distance, length_units, locale_compare, service_result, slice_units};
use crate::view::{Config, ToolError, ToolResult, View};

const MAX_COMMANDS: usize = 256;
const MAX_FILE_COMMANDS: usize = 50_000;
/// A block whose scope the file's structure does not determine; scope checks are skipped.
const UNKNOWN_SCOPE: &str = "unknown";
const UNKNOWN_ID_IN_GAME: &str = "; the game loads the file, but this command does nothing";
const REPLY_BYTES: usize = 16_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Effect,
    Trigger,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Effect => "effect",
            Kind::Trigger => "trigger",
        }
    }

    fn other(self) -> Kind {
        match self {
            Kind::Effect => Kind::Trigger,
            Kind::Trigger => Kind::Effect,
        }
    }
}

/// The arguments of `hoi4.script_validate`, checked by the caller's schema.
#[derive(Debug, Clone)]
pub struct ValidateRequest {
    pub source: Option<String>,
    pub path: Option<String>,
    pub kind: Option<Kind>,
    pub scope: Option<String>,
    pub documentation: &'static str,
    pub bindings: Vec<(String, String)>,
    pub limit: usize,
    pub closure: bool,
    /// Add what the engine's rules find in the file. A call that checks many files runs the
    /// whole-mod check once itself.
    pub rules: bool,
}

impl ValidateRequest {
    pub fn file(path: String, limit: usize) -> ValidateRequest {
        ValidateRequest {
            source: None,
            path: Some(path),
            kind: None,
            scope: None,
            documentation: "game_doc",
            bindings: Vec::new(),
            limit,
            closure: false,
            rules: false,
        }
    }

    pub fn from_value(arguments: &Value) -> ToolResult<ValidateRequest> {
        let text = |name: &str| arguments.get(name).and_then(Value::as_str).map(str::to_string);
        let kind = match arguments.get("kind").and_then(Value::as_str) {
            Some("effect") => Some(Kind::Effect),
            Some("trigger") => Some(Kind::Trigger),
            _ => None,
        };
        let documentation = if arguments.get("documentation").and_then(Value::as_str) == Some("script_doc") { "script_doc" } else { "game_doc" };
        let bindings = arguments
            .get("bindings")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(|b| Some((b.get("name")?.as_str()?.to_string(), b.get("scope")?.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        Ok(ValidateRequest {
            source: text("source"),
            path: text("path"),
            kind,
            scope: text("scope"),
            documentation,
            bindings,
            limit: arguments.get("limit").and_then(Value::as_u64).unwrap_or(12) as usize,
            closure: arguments.get("closure").and_then(Value::as_bool) == Some(true),
            rules: true,
        })
    }
}

/// A documented command: its section as a citation, the scopes it supports and whether the
/// documentation disagrees with itself.
struct Signature {
    reference: Value,
    scopes: Vec<String>,
    conflict: bool,
}

#[derive(Clone, Default)]
struct Catalog {
    order: Vec<String>,
    map: HashMap<String, Arc<Signature>>,
}

impl Catalog {
    fn get(&self, name: &str) -> Option<&Arc<Signature>> {
        self.map.get(name)
    }

    fn insert_new(&mut self, name: &str, signature: Arc<Signature>) {
        if !self.map.contains_key(name) {
            self.order.push(name.to_string());
            self.map.insert(name.to_string(), signature);
        }
    }
}

/// The documentation of one source, read once.
struct DocCatalogs {
    effect: Catalog,
    trigger: Catalog,
    dynamic_variables: HashSet<String>,
    sources: HashMap<String, String>,
    skipped: usize,
    implicit: Vec<(String, String)>,
}

fn identifier_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^[a-z_][a-z0-9_]{0,255}$", false))
}

fn doc_file_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^(effects?|triggers?)_(?:documentation|docs)\.(?:md|log)$", false))
}

fn scope_line() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"(?m)^\s*(?:\*\s*)?Supported Scopes:\s*(.+?)\s*$", true))
}

fn scope_list() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^[a-z_,\s]+$", true))
}

fn listed_names() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"(?m)\A[A-Za-z ]+:\s*([a-z0-9_,\s]+?)\.?\s*$", false))
}

fn usage_line() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"(?m)^Usage:\s*<[A-Za-z]+>", false))
}

/// `/^Supported (?!Scopes|Targets)[A-Za-z ]+:\s*([a-z0-9_,\s]+?)\.?\s*$/mu` on `body`.
fn listed_in(body: &str) -> Option<String> {
    let mut start = 0;
    loop {
        let at = if start == 0 && body.starts_with("Supported ") { Some(0) } else { body[start..].find("\nSupported ").map(|i| start + i + 1) };
        let at = at?;
        let rest = &body[at + "Supported ".len()..];
        if !rest.starts_with("Scopes")
            && !rest.starts_with("Targets")
            && let Some(found) = listed_names().captures(rest)
        {
            return Some(found[1].to_string());
        }
        start = at + 1;
        if start >= body.len() {
            return None;
        }
    }
}

fn read_docs(view: &View, source: &'static str) -> ToolResult<DocCatalogs> {
    let found: Inventory = inventory(view, source)?;
    let mut catalogs = DocCatalogs {
        effect: Catalog::default(),
        trigger: Catalog::default(),
        dynamic_variables: HashSet::new(),
        sources: HashMap::new(),
        skipped: found.skipped,
        implicit: Vec::new(),
    };
    let mut implicit_seen: HashSet<String> = HashSet::new();
    let mut conflicts: HashMap<(Kind, String), bool> = HashMap::new();
    for section in &found.sections {
        let filename = crate::paths::basename(&section.path).to_lowercase();
        if filename == "dynamic_variables_documentation.md" && identifier_name().is_match(&section.heading) {
            catalogs.dynamic_variables.insert(section.heading.clone());
        }
        let Some(matched) = doc_file_name().captures(&filename) else { continue };
        catalogs.sources.insert(section.path.clone(), section.revision.clone());
        if !identifier_name().is_match(&section.heading) {
            continue;
        }
        let body = section.lines.join("\n");
        let Some(line) = scope_line().captures(&body) else { continue };
        if !scope_list().is_match(&line[1]) {
            continue;
        }
        let mut scopes: Vec<String> = Vec::new();
        for part in line[1].to_lowercase().split(|c: char| c == ',' || is_js_space(c)) {
            if !part.is_empty() && !scopes.iter().any(|s| s == part) {
                scopes.push(part.to_string());
            }
        }
        scopes.sort_by(|a, b| compare_code_units(a, b));
        let kind = if matched[1].starts_with("effect") { Kind::Effect } else { Kind::Trigger };
        if kind == Kind::Trigger
            && usage_line().is_match(&body)
            && let Some(listed) = listed_in(&body)
        {
            for name in listed.split(|c: char| c == ',' || is_js_space(c)).filter(|n| !n.is_empty()) {
                if implicit_seen.insert(name.to_string()) {
                    catalogs.implicit.push((name.to_string(), section.heading.clone()));
                }
            }
        }
        let catalog = match kind {
            Kind::Effect => &mut catalogs.effect,
            Kind::Trigger => &mut catalogs.trigger,
        };
        match catalog.map.get(&section.heading) {
            Some(previous) => {
                if previous.scopes != scopes {
                    conflicts.insert((kind, section.heading.clone()), true);
                }
            }
            None => {
                let reference = json!({
                    "id": section.id,
                    "revision": section.revision,
                    "source": section.source,
                    "title": section.title,
                    "heading": section.heading,
                    "path": section.path,
                    "startLine": section.start_line,
                    "endLine": section.end_line,
                    "excerpt": section.excerpt,
                    "authority": section.authority,
                });
                catalog.insert_new(&section.heading, Arc::new(Signature { reference, scopes, conflict: false }));
            }
        }
    }
    for ((kind, name), _) in conflicts {
        let catalog = if kind == Kind::Effect { &mut catalogs.effect } else { &mut catalogs.trigger };
        if let Some(signature) = catalog.map.get(&name).cloned() {
            catalog.map.insert(name, Arc::new(Signature { reference: signature.reference.clone(), scopes: signature.scopes.clone(), conflict: true }));
        }
    }
    Ok(catalogs)
}

impl DocCatalogs {
    /// The catalogs a check reads: generic triggers such as `building_count_trigger` are written
    /// with a listed name as the key (`arms_factory > 2`), so each listed name checks as that trigger.
    fn catalogs(&self, file_implicit: &[(String, String)]) -> (Catalog, Catalog) {
        let mut trigger = self.trigger.clone();
        for (name, heading) in self.implicit.iter().chain(file_implicit.iter()) {
            if let Some(signature) = trigger.get(heading).cloned() {
                trigger.insert_new(name, signature);
            }
        }
        (self.effect.clone(), trigger)
    }
}

struct IdentifierRule {
    command: &'static str,
    value: Option<IdentifierKind>,
    fields: &'static [(&'static str, IdentifierKind)],
}

const IDENTIFIER_ARGUMENTS: [IdentifierRule; 16] = [
    IdentifierRule { command: "add_ideas", value: Some(IdentifierKind::Idea), fields: &[] },
    IdentifierRule { command: "remove_ideas", value: Some(IdentifierKind::Idea), fields: &[] },
    IdentifierRule { command: "has_idea", value: Some(IdentifierKind::Idea), fields: &[] },
    IdentifierRule { command: "add_timed_idea", value: None, fields: &[("idea", IdentifierKind::Idea)] },
    IdentifierRule { command: "modify_timed_idea", value: None, fields: &[("idea", IdentifierKind::Idea)] },
    IdentifierRule { command: "activate_decision", value: Some(IdentifierKind::Decision), fields: &[] },
    IdentifierRule { command: "activate_targeted_decision", value: None, fields: &[("decision", IdentifierKind::Decision)] },
    IdentifierRule { command: "has_completed_focus", value: Some(IdentifierKind::Focus), fields: &[] },
    IdentifierRule { command: "complete_national_focus", value: Some(IdentifierKind::Focus), fields: &[] },
    IdentifierRule { command: "uncomplete_national_focus", value: Some(IdentifierKind::Focus), fields: &[] },
    IdentifierRule { command: "has_tech", value: Some(IdentifierKind::Technology), fields: &[] },
    IdentifierRule { command: "country_event", value: Some(IdentifierKind::Event), fields: &[("id", IdentifierKind::Event)] },
    IdentifierRule { command: "news_event", value: Some(IdentifierKind::Event), fields: &[("id", IdentifierKind::Event)] },
    IdentifierRule { command: "state_event", value: Some(IdentifierKind::Event), fields: &[("id", IdentifierKind::Event)] },
    IdentifierRule { command: "unit_leader_event", value: Some(IdentifierKind::Event), fields: &[("id", IdentifierKind::Event)] },
    IdentifierRule { command: "operative_leader_event", value: Some(IdentifierKind::Event), fields: &[("id", IdentifierKind::Event)] },
];

fn identifier_rule(command: &str) -> Option<&'static IdentifierRule> {
    IDENTIFIER_ARGUMENTS.iter().find(|rule| rule.command == command)
}

fn dynamic_value() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"[\[\]$@:]|^(?:yes|no)$", false))
}

fn scope_target() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        jsre::must(r"^(?:(?:ROOT|THIS|PREV|FROM|root|this|prev|from)(?:\.(?:ROOT|THIS|PREV|FROM|OWNER|CONTROLLER|root|this|prev|from|owner|controller))*|[A-Z][A-Z0-9]{2}|(?:event_target|var):[\w.@:]+)$", false)
    })
}

fn tag_like() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^[A-Z][A-Z0-9]{2}$", false))
}

fn digits() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^\d+$", false))
}

fn chained_keyword() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^(?:root|this|prev|from)(?:\.(?:root|this|prev|from))*$", true))
}

fn target_prefix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^(?:event_target|var|mio|sp):", false))
}

fn iterator_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^(?:every|random|any|all)_(?:(?:owned|controlled|neighbor)_)?(state|country)$", false))
}

/// Scope links: the scopes each link is usable in and the scope it enters.
fn scope_link(name: &str) -> Option<(&'static [&'static str], &'static str)> {
    match name {
        "owner" => Some((&["state", "character", "combatant"], "country")),
        "controller" => Some((&["state", "country"], "country")),
        "capital_scope" => Some((&["country", "state"], "state")),
        "overlord" => Some((&["country"], "country")),
        "faction_leader" => Some((&["country"], "country")),
        _ => None,
    }
}

fn event_scope(key: &str) -> Option<&'static str> {
    match key {
        "country_event" | "news_event" => Some("country"),
        "state_event" => Some("state"),
        "unit_leader_event" => Some("unit_leader"),
        "operative_leader_event" => Some("character"),
        _ => None,
    }
}

/// A command or link documented for `scopes` is usable in `scope`.
fn scope_accepts(scopes: &[String], scope: &str) -> bool {
    scopes.iter().any(|s| s == scope) || (scope == "unit_leader" && scopes.iter().any(|s| s == "character" || s == "country"))
}

fn link_trigger(name: &str) -> Option<&'static str> {
    match name {
        "owner" => Some("is_owned_by"),
        "controller" => Some("is_controlled_by"),
        _ => None,
    }
}

const OPTION_METADATA: [&str; 5] = ["name", "ai_chance", "original_recipient_only", "highlight_states", "is_triggered_only"];
const DECISION_TRIGGERS: [&str; 6] = ["allowed", "visible", "available", "cancel_trigger", "remove_trigger", "activation"];
const DECISION_EFFECTS: [&str; 4] = ["complete_effect", "remove_effect", "timeout_effect", "cancel_effect"];
const FOCUS_TRIGGERS: [&str; 4] = ["available", "bypass", "cancel", "allow_branch"];
const FOCUS_EFFECTS: [&str; 4] = ["completion_reward", "select_effect", "cancel_effect", "bypass_effect"];
const BOOLEAN_COMMANDS: [&str; 6] = ["AND", "OR", "NOT", "XOR", "NAND", "NOR"];
const CONTAINERS: [&str; 8] = ["and", "or", "not", "xor", "nand", "nor", "hidden_trigger", "hidden_effect"];
const CONDITIONALS: [&str; 3] = ["if", "else_if", "else"];
const ITERATOR_PARAMETERS: [&str; 4] = ["tooltip", "random_select_amount", "display_individual_scopes", "count"];

/// An effect or trigger body of a file with the scope its structure fixes.
struct ScriptRoot<'e, 'a> {
    entries: Vec<&'e Entry<'a>>,
    start: u32,
    kind: Kind,
    scope: &'static str,
    /// Set for an on_action whose FROM and FROM.FROM are known.
    from: Option<&'static Scopes>,
}

fn block_entries<'e, 'a>(block: &'e Block<'a>) -> Vec<&'e Entry<'a>> {
    block.entries.iter().collect()
}

/// The effect and trigger bodies of a mod file, with the scope its structure fixes. Families whose
/// scope depends on the caller, such as scripted helpers and on actions, are checked without scope
/// rules. An unrecognized family yields no roots.
fn script_roots<'e, 'a>(relative: &str, root: &'e Block<'a>) -> (&'static str, Vec<ScriptRoot<'e, 'a>>) {
    let file = relative.replace('\\', "/").to_lowercase();
    let mut roots: Vec<ScriptRoot<'e, 'a>> = Vec::new();
    let top: Vec<&'e Assignment<'a>> = assignments(root).collect();
    let add = |roots: &mut Vec<ScriptRoot<'e, 'a>>, block: Option<&'e Block<'a>>, kind: Kind, scope: &'static str| {
        if let Some(block) = block {
            roots.push(ScriptRoot { entries: block_entries(block), start: block.start, kind, scope, from: None });
        }
    };
    if file.starts_with("events/") {
        for event in &top {
            let Some(scope) = event_scope(&event.key.value) else { continue };
            let Some(body) = block_of(event) else { continue };
            for entry in assignments(body) {
                let key = entry.key.value.as_ref();
                if key == "trigger" || key == "show_major" {
                    add(&mut roots, block_of(entry), Kind::Trigger, scope);
                } else if key == "immediate" || key == "after" {
                    add(&mut roots, block_of(entry), Kind::Effect, scope);
                } else if key == "option" {
                    let Some(option) = block_of(entry) else { continue };
                    let effects: Vec<&'e Entry<'a>> = option
                        .entries
                        .iter()
                        .filter(|child| match child {
                            Entry::Assignment(a) => a.key.value != "trigger" && !OPTION_METADATA.contains(&a.key.value.as_ref()),
                            _ => true,
                        })
                        .collect();
                    for child in assignments(option) {
                        if child.key.value == "trigger" {
                            add(&mut roots, block_of(child), Kind::Trigger, scope);
                        }
                    }
                    if !effects.is_empty() {
                        roots.push(ScriptRoot { entries: effects, start: option.start, kind: Kind::Effect, scope, from: None });
                    }
                }
            }
        }
        return ("events", roots);
    }
    if file.starts_with("common/decisions/") && !file.starts_with("common/decisions/categories/") {
        for category in &top {
            let Some(inner) = block_of(category) else { continue };
            for decision in assignments(inner) {
                let Some(body) = block_of(decision) else { continue };
                for entry in assignments(body) {
                    let key = entry.key.value.as_ref();
                    if DECISION_TRIGGERS.contains(&key) {
                        add(&mut roots, block_of(entry), Kind::Trigger, "country");
                    } else if key == "target_trigger" {
                        add(&mut roots, block_of(entry), Kind::Trigger, UNKNOWN_SCOPE);
                    } else if DECISION_EFFECTS.contains(&key) {
                        add(&mut roots, block_of(entry), Kind::Effect, "country");
                    }
                }
            }
        }
        return ("decisions", roots);
    }
    if file.starts_with("common/national_focus/") {
        let mut focuses: Vec<&'e Assignment<'a>> = Vec::new();
        for entry in &top {
            if entry.key.value == "shared_focus" {
                focuses.push(entry);
            } else if entry.key.value == "focus_tree" {
                if let Some(tree) = block_of(entry) {
                    focuses.extend(assignments(tree).filter(|child| child.key.value == "focus"));
                }
            }
        }
        for focus in focuses {
            let Some(body) = block_of(focus) else { continue };
            for entry in assignments(body) {
                let key = entry.key.value.as_ref();
                if FOCUS_TRIGGERS.contains(&key) {
                    add(&mut roots, block_of(entry), Kind::Trigger, "country");
                } else if FOCUS_EFFECTS.contains(&key) {
                    add(&mut roots, block_of(entry), Kind::Effect, "country");
                }
            }
        }
        return ("national_focus", roots);
    }
    if file.starts_with("common/scripted_effects/") || file.starts_with("common/scripted_triggers/") {
        let kind = if file.starts_with("common/scripted_effects/") { Kind::Effect } else { Kind::Trigger };
        for helper in &top {
            add(&mut roots, block_of(helper), kind, UNKNOWN_SCOPE);
        }
        return (if kind == Kind::Effect { "scripted_effects" } else { "scripted_triggers" }, roots);
    }
    if file.starts_with("common/on_actions/") {
        for container in &top {
            let Some(actions) = block_of(container) else { continue };
            for action in assignments(actions) {
                let Some(body) = block_of(action) else { continue };
                for entry in assignments(body) {
                    if entry.key.value == "effect" {
                        match (hse::on_action_scopes(&action.key.value), block_of(entry)) {
                            (None, block) => add(&mut roots, block, Kind::Effect, UNKNOWN_SCOPE),
                            (Some(from), Some(block)) => roots.push(ScriptRoot {
                                entries: block_entries(block),
                                start: block.start,
                                kind: Kind::Effect,
                                scope: "country",
                                from: Some(from),
                            }),
                            (Some(_), None) => {}
                        }
                    }
                }
            }
        }
        return ("on_actions", roots);
    }
    if file.starts_with("common/ideas/") {
        return ("ideas", roots);
    }
    ("unsupported", roots)
}

/// One finding of the check.
#[derive(Clone)]
struct Finding {
    code: String,
    status: &'static str,
    command: String,
    kind: &'static str,
    scope: String,
    line: u32,
    column: u32,
    message: String,
    suggestions: Vec<String>,
    reference: Option<Value>,
}

impl Finding {
    fn to_json(&self) -> Value {
        let mut out = json!({
            "code": self.code,
            "status": self.status,
            "command": self.command,
            "kind": self.kind,
            "scope": self.scope,
            "line": self.line,
            "column": self.column,
            "message": self.message,
            "suggestions": self.suggestions,
        });
        if let Some(reference) = &self.reference {
            out["reference"] = reference.clone();
        }
        out
    }
}

/// What a file check knows besides the file's bytes.
struct FileContext<'c> {
    path: String,
    relative: String,
    derived: &'c Derived,
    /// The engine's findings about this file that need the whole mod.
    rules: Option<Vec<EngineFinding>>,
}

struct Walker<'c, 'd> {
    text: &'d SourceText,
    positions: Positions<'d>,
    effect: &'c Catalog,
    trigger: &'c Catalog,
    dynamic_variables: &'c HashSet<String>,
    file: Option<&'c FileContext<'c>>,
    identifiers: Option<&'c Derived>,
    bindings: HashMap<String, String>,
    root_scope: String,
    root_from: Option<&'static Scopes>,
    findings: Vec<Finding>,
    visited: usize,
    command_limit: usize,
    checked_commands: usize,
    argument_blocks_unchecked: usize,
    suggestion_budget: i64,
}

fn suggestions_for<'n>(target: &str, candidates: impl Iterator<Item = &'n String>, budget: &mut i64) -> Vec<String> {
    let units = length_units(target);
    if units > 128 {
        return Vec::new();
    }
    let target_units: Vec<u16> = target.encode_utf16().collect();
    let mut scored: Vec<(usize, &String)> = Vec::new();
    for candidate in candidates {
        let candidate_units: Vec<u16> = candidate.encode_utf16().collect();
        if candidate_units.len().abs_diff(units) > 3 {
            continue;
        }
        let allowed = *budget > 0;
        *budget -= 1;
        if !allowed {
            continue;
        }
        let distance = edit_distance(&target_units, &candidate_units);
        if distance <= 3 {
            scored.push((distance, candidate));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| locale_compare(a.1, b.1)));
    scored.into_iter().take(3).map(|(_, name)| name.clone()).collect()
}

impl<'c, 'd> Walker<'c, 'd> {
    fn catalog(&self, kind: Kind) -> &'c Catalog {
        if kind == Kind::Effect { self.effect } else { self.trigger }
    }

    fn line_column(&self, start: u32) -> (u32, u32) {
        let at = self.positions.position(start);
        (at[0], at[1])
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &mut self,
        node: &Assignment<'_>,
        kind: Kind,
        scope: &str,
        code: &str,
        status: &'static str,
        message: String,
        suggestions: Vec<String>,
        reference: Option<Value>,
    ) {
        // A file check lists only problems; matching commands are counted, not itemized.
        if self.file.is_some() && (status == "supported" || code == "SCRIPT_ARGUMENT_BLOCK_UNCHECKED") {
            return;
        }
        let (line, column) = self.line_column(node.key.start);
        self.findings.push(Finding {
            code: code.to_string(),
            status,
            command: slice_units(&node.key.value, 256),
            kind: kind.name(),
            scope: scope.to_string(),
            line,
            column,
            message,
            suggestions,
            reference,
        });
    }

    /// Reports identifier arguments of a native command that name nothing the workspace defines.
    fn check_identifiers(&mut self, entry: &Assignment<'_>, kind: Kind, scope: &str) {
        let Some(rule) = identifier_rule(&entry.key.value) else { return };
        let Some(identifiers) = self.identifiers else { return };
        let mut values: Vec<(&Assignment<'_>, String, IdentifierKind)> = Vec::new();
        match &entry.value {
            Node::Scalar(scalar) => {
                if let Some(target) = rule.value {
                    values.push((entry, scalar.value.to_string(), target));
                }
            }
            Node::Block(block) => {
                for child in &block.entries {
                    match child {
                        Entry::Scalar(scalar) => {
                            if let Some(target) = rule.value {
                                values.push((entry, scalar.value.to_string(), target));
                            }
                        }
                        Entry::Assignment(child) => {
                            if let Node::Scalar(scalar) = &child.value
                                && let Some((_, target)) = rule.fields.iter().find(|(name, _)| *name == child.key.value)
                            {
                                values.push((child, scalar.value.to_string(), *target));
                            }
                        }
                        Entry::Block(_) => {}
                    }
                }
            }
        }
        for (node, value, target) in values {
            if dynamic_value().is_match(&value) {
                continue;
            }
            let Some(known) = identifiers.ids.get(&target) else { continue };
            if known.set.contains(&value) {
                continue;
            }
            // The game finds these ids without case.
            if known.lowercase().contains(&value.to_lowercase()) {
                continue;
            }
            let suggestions = suggestions_for(&value, known.ordered.iter(), &mut self.suggestion_budget);
            let complete = identifiers.complete();
            let message = format!(
                "{} names {} {}, which {}",
                entry.key.value,
                target.name(),
                slice_units(&value, 256),
                if complete {
                    format!("no loaded file defines{UNKNOWN_ID_IN_GAME}")
                } else {
                    "the indexed files do not define (the index is incomplete)".to_string()
                }
            );
            self.report(node, kind, scope, "SCRIPT_ARGUMENT_UNKNOWN_ID", if complete { "warning" } else { "unresolved" }, message, suggestions, None);
        }
    }

    /// An `hse_` flag of a snippet: a name the extender has, set as the kind of flag it reads.
    fn check_hse_flag(&mut self, entry: &Assignment<'_>, kind: Kind, scope: &str) {
        let key: &str = &entry.key.value;
        let Some(family) = ["set_", "modify_", "clr_", "has_"].iter().find_map(|p| key.strip_prefix(p)).and_then(|rest| rest.strip_suffix("_flag")) else {
            return;
        };
        if !["country", "state", "global"].contains(&family) {
            return;
        }
        let value = match &entry.value {
            Node::Scalar(scalar) => Some(scalar),
            Node::Block(block) => block.assignments().find(|child| child.key.value == "flag").and_then(|child| match &child.value {
                Node::Scalar(scalar) => Some(scalar),
                Node::Block(_) => None,
            }),
        };
        let Some(flag) = value.map(|scalar| scalar.value.as_ref()) else { return };
        if !flag.starts_with("hse_") || flag.contains(['[', '$', '@', '?', '^']) {
            return;
        }
        match hse::find(flag).filter(|known| known.kind == "flag") {
            None => {
                let suggestions = closest(flag, &hse::flag_names());
                // A mod's own flag in the extender's namespace works; it may also be a mistyped one.
                let message = format!("The extender has no flag {}{}", slice_units(flag, 128), did_you_mean(&suggestions));
                self.report(entry, kind, scope, "SCRIPT_HSE_UNKNOWN_NAME", "warning", message, suggestions, None);
            }
            Some(known) => {
                let wanted = known.scope.as_deref().unwrap_or("null");
                if wanted != family {
                    let message = format!("{} is a {wanted} flag; as a {family} flag the extender never sees it", slice_units(flag, 128));
                    self.report(entry, kind, scope, "SCRIPT_HSE_FLAG_SCOPE", "error", message, vec![format!("set_{wanted}_flag")], None);
                }
            }
        }
    }

    fn walk(&mut self, entries: &[&Entry<'_>], kind: Kind, scope: &str, previous: Option<&str>) {
        for entry in entries {
            self.visited += 1;
            if self.visited > self.command_limit {
                return;
            }
            let Entry::Assignment(entry) = entry else {
                let start = match entry {
                    Entry::Scalar(scalar) => scalar.start,
                    Entry::Block(block) => block.start,
                    Entry::Assignment(_) => 0,
                };
                let (line, column) = self.line_column(start);
                self.findings.push(Finding {
                    code: "SCRIPT_EXPECTED_COMMAND".into(),
                    status: "error",
                    command: String::new(),
                    kind: kind.name(),
                    scope: scope.to_string(),
                    line,
                    column,
                    message: "Expected a command assignment in this effect or trigger body".into(),
                    suggestions: Vec::new(),
                    reference: None,
                });
                continue;
            };
            let raw: &str = &entry.key.value;
            if raw.starts_with('@') {
                continue;
            }
            let name: String = if BOOLEAN_COMMANDS.contains(&raw) { raw.to_lowercase() } else { raw.to_string() };
            // FROM and FROM.FROM of an extender on_action are fixed by the extender.
            if let (Some(from), Node::Block(block)) = (self.root_from, &entry.value)
                && (raw.eq_ignore_ascii_case("from") || raw.eq_ignore_ascii_case("from.from"))
            {
                let linked = if raw.contains('.') { from.from_from.as_deref() } else { from.from.as_deref() };
                if linked.is_none() {
                    let message = format!("The extender sets no {} for this on_action", raw.to_uppercase());
                    self.report(entry, kind, scope, "SCRIPT_HSE_FROM_UNSET", "warning", message, Vec::new(), None);
                }
                let inner = block_entries(block);
                self.walk(&inner, kind, linked.unwrap_or(UNKNOWN_SCOPE), Some(scope));
                continue;
            }
            let explicit: Option<String> = match raw {
                "ROOT" => Some(self.root_scope.clone()),
                "THIS" => Some(scope.to_string()),
                "PREV" => previous.map(str::to_string),
                other => self.bindings.get(other).cloned(),
            };
            let fixed: Option<&'static str> = if tag_like().is_match(raw) && !["ROOT", "THIS", "PREV", "FROM", "AND", "NOT", "XOR", "NOR"].contains(&raw) {
                Some("country")
            } else if digits().is_match(raw) {
                Some("state")
            } else {
                None
            };
            let block_value = match &entry.value {
                Node::Block(block) => Some(block),
                Node::Scalar(_) => None,
            };
            if let Some(block) = block_value
                && (explicit.is_some() || fixed.is_some())
            {
                let inner = block_entries(block);
                let next = explicit.clone().unwrap_or_else(|| fixed.unwrap_or(UNKNOWN_SCOPE).to_string());
                self.walk(&inner, kind, &next, Some(scope));
                continue;
            }
            // `owner = ROOT` or `owner = GER` is not a trigger: the game drops it at load.
            let lower = raw.to_lowercase();
            if let (Some(_), Kind::Trigger, Node::Scalar(value)) = (scope_link(&lower), kind, &entry.value) {
                let operator = &self.text.text[entry.operator.0 as usize..entry.operator.1 as usize];
                if operator == "=" && scope_target().is_match(&value.value) {
                    self.checked_commands += 1;
                    let replacement = link_trigger(&lower);
                    let message = format!(
                        "{raw} is a scope link, not a trigger; the game drops it and the condition always passes{}",
                        replacement.map_or(String::new(), |r| format!(". Use {r} = {}", slice_units(&value.value, 64)))
                    );
                    self.report(
                        entry,
                        kind,
                        scope,
                        "SCRIPT_SCOPE_LINK_AS_TRIGGER",
                        "error",
                        message,
                        replacement.map(|r| vec![r.to_string()]).unwrap_or_default(),
                        None,
                    );
                    continue;
                }
            }
            if let (Some((from, to)), Some(block)) = (scope_link(&lower), block_value) {
                self.checked_commands += 1;
                if scope != UNKNOWN_SCOPE && !scope_accepts(&from.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(), scope) {
                    let message = format!("{raw} is usable only within {} scope", from.join(", "));
                    self.report(entry, kind, scope, "SCRIPT_SCOPE_LINK_WRONG_SCOPE", "error", message, Vec::new(), None);
                }
                let inner = block_entries(block);
                self.walk(&inner, kind, to, Some(scope));
                continue;
            }
            // A file has no caller to declare FROM, chained links or targets; their blocks are still
            // checked for command kinds, without scope rules.
            if let (Some(file), Some(block)) = (self.file, block_value) {
                let _ = file;
                if chained_keyword().is_match(raw) || target_prefix().is_match(raw) {
                    let keyword = raw.to_uppercase();
                    let next: String = match keyword.as_str() {
                        "ROOT" => self.root_scope.clone(),
                        "THIS" => scope.to_string(),
                        "PREV" => previous.unwrap_or(UNKNOWN_SCOPE).to_string(),
                        _ => UNKNOWN_SCOPE.to_string(),
                    };
                    let inner = block_entries(block);
                    self.walk(&inner, kind, &next, Some(scope));
                    continue;
                }
            }
            let signature = self.catalog(kind).get(&name).cloned();
            if signature.is_none()
                && let Some(file) = self.file
            {
                let helpers = if kind == Kind::Effect { &file.derived.effects } else { &file.derived.triggers };
                if helpers.contains(&name) {
                    // A scripted helper of the mod; its own file is checked separately.
                    self.checked_commands += 1;
                    continue;
                }
            }
            // Only a scalar comparison (`num_owned_states > 1`) misuses a dynamic variable.
            if signature.is_none() && kind == Kind::Trigger && block_value.is_none() && self.dynamic_variables.contains(&name) {
                let message = format!("{name} is a documented dynamic variable, not a trigger; compare it with check_variable");
                self.report(entry, kind, scope, "SCRIPT_DYNAMIC_VARIABLE_AS_TRIGGER", "error", message, vec!["check_variable".to_string()], None);
                continue;
            }
            if signature.is_none() && kind == Kind::Trigger && name.starts_with("hse_") {
                let triggers = hse::triggers();
                let known = triggers.contains(&name.as_str());
                if known || !(name.starts_with("hse_missing_") || name.starts_with("hse_native_")) {
                    let suggestions = if known { Vec::new() } else { closest(&name, &triggers) };
                    let (code, message) = if known {
                        (
                            "SCRIPT_HSE_STUB_MISSING",
                            format!(
                                "{name} is asked without its stub: ship common/scripted_triggers/{name}.txt, or the game drops the line and the condition passes"
                            ),
                        )
                    } else {
                        ("SCRIPT_HSE_UNKNOWN_NAME", format!("The extender has no trigger {name}, and the mod defines none{}", did_you_mean(&suggestions)))
                    };
                    self.report(entry, kind, scope, code, "error", message, suggestions, None);
                    continue;
                }
            }
            // else_if and else are control flow even where the documentation lists only `if`.
            if signature.is_none() && !CONDITIONALS.contains(&name.as_str()) && !CONTAINERS.contains(&name.as_str()) {
                let other = self.catalog(kind.other()).get(&name).cloned();
                let candidates = self.catalog(kind).order.iter();
                let suggestions = suggestions_for(&name, candidates, &mut self.suggestion_budget);
                let (code, status, message, reference) = match &other {
                    None => (
                        "SCRIPT_COMMAND_UNRESOLVED",
                        "unresolved",
                        format!(
                            "Not documented as a native command in the selected source; inspect scripted helpers or declare the scope binding{}",
                            if suggestions.is_empty() { String::new() } else { format!(". Did you mean {}?", suggestions.join(", ")) }
                        ),
                        None,
                    ),
                    Some(other) => (
                        "SCRIPT_COMMAND_WRONG_KIND",
                        "error",
                        format!("Documented as a {}, not a {}", kind.other().name(), kind.name()),
                        Some(other.reference.clone()),
                    ),
                };
                self.report(entry, kind, scope, code, status, message, suggestions, reference);
                continue;
            }
            self.checked_commands += 1;
            if let Some(signature) = &signature {
                let wrong_scope = scope != UNKNOWN_SCOPE && !signature.scopes.iter().any(|s| s == "any") && !scope_accepts(&signature.scopes, scope);
                let (code, status, message) = if signature.conflict {
                    ("SCRIPT_DOCUMENTATION_CONFLICT", "unresolved", "Conflicting supported scopes in the selected documentation".to_string())
                } else if wrong_scope {
                    ("SCRIPT_COMMAND_WRONG_SCOPE", "error", format!("Supported scopes: {}", signature.scopes.join(", ")))
                } else {
                    ("SCRIPT_COMMAND_SUPPORTED", "supported", "Command kind and declared scope match the selected documentation".to_string())
                };
                self.report(entry, kind, scope, code, status, message, Vec::new(), Some(signature.reference.clone()));
                self.check_identifiers(entry, kind, scope);
                // A file's extender flags are judged by the engine with the whole mod.
                if self.file.is_none() {
                    self.check_hse_flag(entry, kind, scope);
                }
                if name == "create_unit" && kind == Kind::Effect && scope == "country" {
                    let message = "create_unit creates nothing in a country scope (measured on 1.20.3), although the documentation allows any scope. Wrap it in capital_scope or random_owned_controlled_state with owner = PREV";
                    self.report(entry, kind, scope, "SCRIPT_CREATE_UNIT_IN_COUNTRY", "error", message.to_string(), vec!["capital_scope".to_string()], None);
                }
            }
            let iterator = iterator_name().captures(&name).map(|c| c[1].to_string());
            let Some(block) = block_value else {
                if CONTAINERS.contains(&name.as_str()) || CONDITIONALS.contains(&name.as_str()) || iterator.is_some() {
                    self.report(
                        entry,
                        kind,
                        scope,
                        "SCRIPT_EXPECTED_BLOCK",
                        "error",
                        "This control command requires a block".into(),
                        Vec::new(),
                        signature.as_ref().map(|s| s.reference.clone()),
                    );
                }
                continue;
            };
            if CONTAINERS.contains(&name.as_str()) {
                let inner = block_entries(block);
                self.walk(&inner, kind, scope, previous);
                continue;
            }
            if CONDITIONALS.contains(&name.as_str()) || iterator.is_some() {
                let child_scope: String = iterator.clone().unwrap_or_else(|| scope.to_string());
                let child_previous: Option<String> = if iterator.is_none() { previous.map(str::to_string) } else { Some(scope.to_string()) };
                for child in &block.entries {
                    match child {
                        Entry::Assignment(assignment) if assignment.key.value == "limit" => match &assignment.value {
                            Node::Block(limit) => {
                                let inner = block_entries(limit);
                                self.walk(&inner, Kind::Trigger, &child_scope, child_previous.as_deref());
                            }
                            Node::Scalar(_) => {
                                self.report(
                                    assignment,
                                    Kind::Trigger,
                                    &child_scope,
                                    "SCRIPT_EXPECTED_BLOCK",
                                    "error",
                                    "limit requires a trigger block".into(),
                                    Vec::new(),
                                    None,
                                );
                            }
                        },
                        Entry::Assignment(assignment) if iterator.is_some() && ITERATOR_PARAMETERS.contains(&assignment.key.value.as_ref()) => {
                            self.argument_blocks_unchecked += 1;
                        }
                        other => {
                            self.walk(&[other], kind, &child_scope, child_previous.as_deref());
                        }
                    }
                }
            } else {
                self.argument_blocks_unchecked += 1;
                self.report(
                    entry,
                    kind,
                    scope,
                    "SCRIPT_ARGUMENT_BLOCK_UNCHECKED",
                    "unresolved",
                    "Native argument block is not validated from prose documentation; read the cited syntax before use".into(),
                    Vec::new(),
                    signature.as_ref().map(|s| s.reference.clone()),
                );
            }
        }
    }
}

fn closest(name: &str, candidates: &[&str]) -> Vec<String> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut scored: Vec<(usize, &str)> =
        candidates.iter().map(|c| (edit_distance(&units, &c.encode_utf16().collect::<Vec<_>>()), *c)).filter(|(distance, _)| *distance <= 3).collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| locale_compare(a.1, b.1)));
    scored.into_iter().take(3).map(|(_, candidate)| candidate.to_string()).collect()
}

fn did_you_mean(suggestions: &[String]) -> String {
    if suggestions.is_empty() { String::new() } else { format!(". Did you mean {}?", suggestions.join(", ")) }
}

fn status_order(status: &str) -> u8 {
    match status {
        "error" => 0,
        "unresolved" => 1,
        "warning" => 2,
        _ => 3,
    }
}

/// Everything one document check needs besides the text.
struct Check<'c> {
    request: &'c ValidateRequest,
    kind: Option<Kind>,
    catalogs: &'c (Catalog, Catalog),
    docs: &'c DocCatalogs,
    file: Option<&'c FileContext<'c>>,
    bytes: Option<&'c [u8]>,
    identifiers: Option<&'c Derived>,
}

fn check_script(check: &Check<'_>) -> ToolResult<Value> {
    let request = check.request;
    if check.file.is_none() && request.source.as_deref().map_or(0, str::len) > 64_000 {
        return Err(ToolError::new("SCRIPT_SOURCE_TOO_LARGE", "Snippet exceeds 64000 UTF-8 bytes"));
    }
    let document_path = check.file.map_or_else(|| "snippet".to_string(), |f| f.path.clone());
    let text = match check.bytes {
        Some(bytes) => SourceText::from_bytes(bytes),
        None => SourceText::from_bytes(request.source.as_deref().unwrap_or("").as_bytes()),
    };
    let document = text.parse();
    let command_limit = if check.file.is_none() { MAX_COMMANDS } else { MAX_FILE_COMMANDS };
    let mut bindings: HashMap<String, String> = HashMap::new();
    for (name, scope) in &request.bindings {
        if bindings.contains_key(name) {
            return Err(ToolError::new("SCRIPT_BINDING_DUPLICATE", "Scope bindings must have unique names"));
        }
        if name == "ROOT" || name == "THIS" || name == "PREV" {
            return Err(ToolError::new("SCRIPT_BINDING_RESERVED", "ROOT, THIS and PREV follow the supplied scope and traversal stack"));
        }
        bindings.insert(name.clone(), scope.clone());
    }
    let positions = Positions::new(&text.text);
    let kind_name = check.kind.map_or("effect", Kind::name);
    let input_scope = request.scope.clone().unwrap_or_else(|| UNKNOWN_SCOPE.to_string());
    let mut walker = Walker {
        text: &text,
        positions,
        effect: &check.catalogs.0,
        trigger: &check.catalogs.1,
        dynamic_variables: &check.docs.dynamic_variables,
        file: check.file,
        identifiers: check.identifiers,
        bindings,
        root_scope: input_scope.clone(),
        root_from: None,
        findings: Vec::new(),
        visited: 0,
        command_limit,
        checked_commands: 0,
        argument_blocks_unchecked: 0,
        suggestion_budget: 4000,
    };
    // A parser warning stays a warning: only errors and blockers make the script invalid.
    let diagnostics = document.diagnostics.retained();
    for diagnostic in diagnostics {
        let located = walker.positions.diagnostic(&document_path, diagnostic);
        let line = located["location"]["start"]["line"].as_u64().unwrap_or(1) as u32;
        let column = located["location"]["start"]["column"].as_u64().unwrap_or(1) as u32;
        walker.findings.push(Finding {
            code: diagnostic.code.to_string(),
            status: if diagnostic.severity == "error" || diagnostic.severity == "blocker" { "error" } else { "warning" },
            command: String::new(),
            kind: kind_name,
            scope: input_scope.clone(),
            line,
            column,
            message: slice_units(&diagnostic.message, 500),
            suggestions: Vec::new(),
            reference: None,
        });
    }
    let (family, roots): (&'static str, Vec<ScriptRoot<'_, '_>>) = match check.file {
        None => (
            "snippet",
            vec![ScriptRoot {
                entries: block_entries(&document.root),
                start: document.root.start,
                kind: check.kind.unwrap_or(Kind::Effect),
                scope: "",
                from: None,
            }],
        ),
        Some(file) => script_roots(&file.relative, &document.root),
    };
    let snippet_scope = input_scope.clone();
    let no_errors = diagnostics.iter().all(|d| d.severity != "error" && d.severity != "blocker");
    if no_errors {
        for root in &roots {
            let scope = if check.file.is_none() { snippet_scope.clone() } else { root.scope.to_string() };
            walker.root_scope = scope.clone();
            walker.root_from = root.from;
            walker.walk(&root.entries, root.kind, &scope, None);
        }
    }
    let file_mode = check.file.is_some();
    let player_text = check.file.filter(|f| family != "snippet" && player_text_family(&f.relative)).map(|f| f.derived.player_text());
    let player_text_checked = player_text.is_some();
    let event_popups = if family == "snippet" || !file_mode { None } else { check.file.map(|f| f.derived.event_popups()) };
    let mut warnings: Vec<TextFinding> = Vec::new();
    if let Some(context) = player_text {
        warnings.extend(player_text_findings(family, &document.root, context));
    }
    if let Some(events) = event_popups {
        warnings.extend(repeated_popup_findings(&document.root, events));
    }
    for finding in &warnings {
        let (line, column) = walker.line_column(finding.offset);
        walker.findings.push(Finding {
            code: finding.code.clone(),
            status: "warning",
            command: slice_units(&finding.command, 256),
            kind: match finding.code.as_str() {
                "SCRIPT_FLAG_TOOLTIP_UNLOCALISED" => "trigger",
                "SCRIPT_EVENT_POPUP_REPEATED" => "effect",
                _ => "text",
            },
            scope: UNKNOWN_SCOPE.to_string(),
            line,
            column,
            message: slice_units(&finding.message, 500),
            suggestions: Vec::new(),
            reference: None,
        });
    }
    if family == "ideas" {
        for finding in idea_key_findings(&document.root) {
            let (line, column) = walker.line_column(finding.offset);
            walker.findings.push(Finding {
                code: finding.code.clone(),
                status: finding.status.unwrap_or("warning"),
                command: slice_units(&finding.command, 256),
                kind: "definition",
                scope: UNKNOWN_SCOPE.to_string(),
                line,
                column,
                message: slice_units(&finding.message, 500),
                suggestions: Vec::new(),
                reference: None,
            });
        }
    }
    let known_mistakes_checked = file_mode && family != "snippet" && family != "unsupported";
    if known_mistakes_checked && let Some(file) = check.file {
        let context = KnownMistakeContext { event_namespaces: file.derived.event_namespaces().clone(), mod_scripted_helpers: file.derived.mod_helpers.clone() };
        for found in known_mistake_findings(family, &document.root, &text.text, &context) {
            let (line, column) = walker.line_column(found.finding.offset);
            walker.findings.push(Finding {
                code: found.finding.code.clone(),
                status: if found.rule.severity == "error" { "error" } else { "warning" },
                command: slice_units(&found.finding.command, 256),
                kind: "definition",
                scope: UNKNOWN_SCOPE.to_string(),
                line,
                column,
                message: slice_units(&found.finding.message, 500),
                suggestions: Vec::new(),
                reference: None,
            });
        }
    }
    let rules = check.file.and_then(|f| f.rules.as_deref());
    for finding in rules.unwrap_or_default() {
        // The command walk already named a missing stub or an unknown trigger on this line.
        let walked = format!("SCRIPT_{}", finding.code);
        if walker.findings.iter().any(|f| f.code == walked && f.line == finding.line) {
            continue;
        }
        walker.findings.push(Finding {
            code: finding.code.clone(),
            status: if finding.severity == "error" { "error" } else { "warning" },
            command: slice_units(finding.subject.as_deref().unwrap_or(""), 256),
            kind: "definition",
            scope: UNKNOWN_SCOPE.to_string(),
            line: finding.line.max(1),
            column: finding.column.max(1),
            message: slice_units(&finding.message, 500),
            suggestions: Vec::new(),
            reference: None,
        });
    }
    let mut findings = std::mem::take(&mut walker.findings);
    let unresolved_count = findings.iter().filter(|f| f.status == "unresolved").count();
    let invalid = findings.iter().any(|f| f.status == "error");
    let truncated = walker.visited > command_limit;
    let unknown_scope_roots = roots.iter().filter(|r| r.scope == UNKNOWN_SCOPE).count();
    let empty = if check.file.is_none() {
        match check.kind.unwrap_or(Kind::Effect) {
            Kind::Effect => check.catalogs.0.map.is_empty(),
            Kind::Trigger => check.catalogs.1.map.is_empty(),
        }
    } else {
        roots.is_empty()
    };
    let skipped = check.docs.skipped;
    let incomplete = unresolved_count > 0 || truncated || skipped > 0 || empty || unknown_scope_roots > 0;
    // A partial result names what is partial, so `null` is never a bare "not sure".
    let unknown_lines: Vec<u32> = roots.iter().filter(|r| r.scope == UNKNOWN_SCOPE).take(8).map(|r| walker.positions.position(r.start)[0]).collect();
    let mut reasons: Vec<String> = Vec::new();
    if unresolved_count > 0 {
        reasons.push(format!(
            "{} could not be resolved (see findings with status unresolved)",
            if unresolved_count == 1 { "1 command".to_string() } else { format!("{unresolved_count} commands") }
        ));
    }
    if truncated {
        reasons.push(format!("only the first {command_limit} commands were checked"));
    }
    if skipped > 0 {
        reasons.push(format!(
            "{} could not be read",
            if skipped == 1 { "1 documentation source".to_string() } else { format!("{skipped} documentation sources") }
        ));
    }
    if empty {
        reasons.push(match check.file {
            None => format!("the documentation lists no {} commands", check.kind.unwrap_or(Kind::Effect).name()),
            Some(file) => format!("no effect or trigger block of a known file family was found in {}", file.path),
        });
    }
    if unknown_scope_roots > 0 {
        reasons.push(format!(
            "{} in a scope this file does not fix (a scripted helper or on_action, at line{} {}{}), so scope rules were not applied there",
            if unknown_scope_roots == 1 { "1 block runs".to_string() } else { format!("{unknown_scope_roots} blocks run") },
            if unknown_lines.len() == 1 { "" } else { "s" },
            unknown_lines.iter().map(u32::to_string).collect::<Vec<_>>().join(", "),
            if unknown_scope_roots > unknown_lines.len() { " and more" } else { "" }
        ));
    }
    findings.sort_by(|a, b| {
        status_order(a.status)
            .cmp(&status_order(b.status))
            .then(a.line.cmp(&b.line))
            .then(a.column.cmp(&b.column))
            .then_with(|| locale_compare(&a.code, &b.code))
    });
    let mut checks = vec!["syntax", "command_kind", "declared_scope"];
    if player_text_checked {
        checks.push("player_text");
    }
    if event_popups.is_some() {
        checks.push("event_popups");
    }
    if known_mistakes_checked {
        checks.push("known_mistakes");
    }
    if check.identifiers.is_some() {
        checks.push("identifier_arguments");
    }
    if rules.is_some() {
        checks.push("engine_rules");
    }
    let mut sources: Vec<(String, String)> = check.docs.sources.iter().map(|(p, r)| (p.clone(), r.clone())).collect();
    sources.sort_by(|a, b| compare_code_units(&format!("{},{}", a.0, a.1), &format!("{},{}", b.0, b.1)));
    let revision = hash_canonical(&Value::Array(sources.iter().map(|(p, r)| json!([p, r])).collect()));
    let total = findings.len();
    let mut result = Map::new();
    result.insert(
        "valid".into(),
        if invalid {
            json!(false)
        } else if incomplete {
            Value::Null
        } else {
            json!(true)
        },
    );
    result.insert("checksPerformed".into(), json!(checks));
    result.insert("parametersChecked".into(), json!(check.identifiers.is_some()));
    result.insert(
        "documentation".into(),
        json!({
            "source": request.documentation,
            "revision": revision,
            "effectCount": check.catalogs.0.map.len(),
            "triggerCount": check.catalogs.1.map.len(),
            "skippedSources": skipped,
        }),
    );
    result.insert("findings".into(), Value::Array(findings.iter().take(request.limit).map(Finding::to_json).collect()));
    result.insert("totalFindings".into(), json!(total));
    result.insert("omittedFindings".into(), json!(total.saturating_sub(request.limit)));
    result.insert("checkedCommands".into(), json!(walker.checked_commands));
    result.insert("unresolvedCount".into(), json!(unresolved_count));
    result.insert("truncated".into(), json!(truncated));
    result.insert("argumentBlocksUnchecked".into(), json!(walker.argument_blocks_unchecked));
    if !reasons.is_empty() {
        result.insert("partialReasons".into(), json!(reasons));
    }
    if let Some(file) = check.file {
        result.insert("file".into(), json!({ "path": file.path, "family": family, "roots": roots.len(), "unknownScopeRoots": unknown_scope_roots }));
    }
    let mut result = Value::Object(result);
    let size = |value: &Value| serde_json::to_string(value).map_or(0, |s| s.len());
    while size(&result) > REPLY_BYTES && result["findings"].as_array().is_some_and(|f| f.len() > 1) {
        if let Some(list) = result["findings"].as_array_mut() {
            list.pop();
        }
    }
    let kept = result["findings"].as_array().map_or(0, Vec::len);
    result["omittedFindings"] = json!(total - kept);
    if size(&result) > REPLY_BYTES {
        return Err(ToolError::new("REFERENCE_RESPONSE_TOO_LARGE", "Command documentation metadata exceeds the bounded reply"));
    }
    Ok(result)
}

/// `playerTextFamily`: the files whose player-facing text and requirement tooltips file mode checks.
fn player_text_family(relative: &str) -> bool {
    let file = relative.replace('\\', "/").to_lowercase();
    file.starts_with("events/")
        || file.starts_with("common/national_focus/")
        || (file.starts_with("common/decisions/") && !file.starts_with("common/decisions/categories/"))
}

/// A snippet that names definitions is checked against a scan.
fn names_identifiers(source: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        let names: Vec<&str> = IDENTIFIER_ARGUMENTS.iter().map(|r| r.command).collect();
        jsre::must(&format!(r"\b(?:{})\s*=", names.join("|")), false)
    });
    re.is_match(source)
}

/// The whole-mod closure of `hoi4.script_validate` (ADR 0083).
fn check_closure(view: &View, config: &Config) -> ToolResult<Value> {
    let roots: Vec<Value> = view
        .raw_roots
        .iter()
        .filter(|root| matches!(root.get("kind").and_then(Value::as_str), Some("game" | "dlc" | "dependency" | "mod" | "fixture")))
        .map(|root| {
            let mut out = Map::new();
            for key in ["kind", "path", "loadOrder", "label"] {
                if let Some(value) = root.get(key) {
                    out.insert(key.to_string(), value.clone());
                }
            }
            out.insert("replacePaths".into(), root.get("replacePaths").cloned().unwrap_or_else(|| json!([])));
            Value::Object(out)
        })
        .collect();
    let request = json!({
        "schema": "hoi4-closure-request/1",
        "roots": roots,
        "patterns": default_patterns(view),
        "limits": { "maxFiles": config.limits.max_files, "maxBytes": config.limits.max_bytes, "maxFileBytes": config.limits.max_file_bytes },
    });
    let (answer, _) = hoi4_engine::closure::respond_json(&request.to_string());
    let response: Value = serde_json::from_str(&answer).map_err(|e| ToolError::new("ENGINE_UNAVAILABLE", format!("the engine answered out of shape: {e}")))?;
    if let Some(error) = response.get("error") {
        return Err(ToolError::new(
            error["code"].as_str().unwrap_or("ENGINE_UNAVAILABLE"),
            error["message"].as_str().unwrap_or("the engine refused the request"),
        ));
    }
    let unknown = response["totals"]["unknown"].as_u64().unwrap_or(0);
    let complete = response["complete"].as_bool().unwrap_or(false);
    let semantic = response["semanticComplete"].as_bool().unwrap_or(false);
    let mut reasons: Vec<String> = Vec::new();
    if unknown > 0 {
        reasons.push(format!("{unknown} references cannot be decided: their target is dynamic, a skipped source may define it, or a variable, flag or event target is read with no visible writer"));
    }
    if !complete {
        reasons.push(format!("The index skipped {} sources that exceed a parsing limit, so a definition may be missing", response["skippedSourceCount"]));
    }
    if !semantic {
        reasons.push("The reference scan skipped a source or reached its ceiling".to_string());
    }
    let verdict = response["verdict"].as_str().unwrap_or("incomplete");
    let closure = json!({
        "verdict": response["verdict"],
        "revision": response["revision"],
        "complete": response["complete"],
        "semanticComplete": response["semanticComplete"],
        "skippedSourceCount": response["skippedSourceCount"],
        "sources": response["sources"],
        "totals": response["totals"],
        "kinds": response["kinds"],
    });
    let mut data = Map::new();
    data.insert(
        "valid".into(),
        match verdict {
            "closed" => json!(true),
            "unresolved" => json!(false),
            _ => Value::Null,
        },
    );
    data.insert("checksPerformed".into(), json!(["closure"]));
    data.insert("parametersChecked".into(), json!(false));
    data.insert("findings".into(), json!([]));
    data.insert("totalFindings".into(), json!(0));
    data.insert("omittedFindings".into(), json!(0));
    data.insert("checkedCommands".into(), json!(0));
    data.insert("unresolvedCount".into(), json!(0));
    data.insert("truncated".into(), json!(false));
    data.insert("argumentBlocksUnchecked".into(), json!(0));
    if !reasons.is_empty() {
        data.insert("partialReasons".into(), json!(reasons.into_iter().take(5).collect::<Vec<_>>()));
    }
    data.insert("closure".into(), closure);
    Ok(Value::Object(data))
}

/// Validates scripts of one workspace; the documentation and the scan are read once and shared by
/// every file checked through it.
pub struct Validator<'v> {
    view: &'v View,
    config: &'v Config,
    docs: HashMap<&'static str, DocCatalogs>,
    derived: Option<Derived>,
}

impl<'v> Validator<'v> {
    pub fn new(view: &'v View, config: &'v Config) -> Validator<'v> {
        Validator { view, config, docs: HashMap::new(), derived: None }
    }

    /// Reads the shared scan now, so the first file check does not pay for it inside a time budget.
    pub fn prepare(&mut self) -> ToolResult<()> {
        if self.derived.is_none() {
            self.derived = Some(Derived::scan(self.view, self.config, &[])?);
        }
        if !self.docs.contains_key("game_doc") {
            self.docs.insert("game_doc", read_docs(self.view, "game_doc")?);
        }
        Ok(())
    }

    fn docs_for(&mut self, source: &'static str) -> ToolResult<&DocCatalogs> {
        if !self.docs.contains_key(source) {
            self.docs.insert(source, read_docs(self.view, source)?);
        }
        Ok(&self.docs[source])
    }

    /// The `data` of one `hoi4.script_validate` call.
    pub fn validate(&mut self, request: &ValidateRequest) -> ToolResult<Value> {
        if request.closure {
            return check_closure(self.view, self.config);
        }
        self.docs_for(request.documentation)?;
        let Some(path) = &request.path else {
            let source = request.source.clone().unwrap_or_default();
            let identifiers = if names_identifiers(&source) {
                if self.derived.is_none() {
                    self.derived = Some(Derived::scan(self.view, self.config, &[])?);
                }
                self.derived.as_ref()
            } else {
                None
            };
            let docs = &self.docs[request.documentation];
            let catalogs = docs.catalogs(&[]);
            let run = |kind: Kind| check_script(&Check { request, kind: Some(kind), catalogs: &catalogs, docs, file: None, bytes: None, identifiers });
            if let Some(kind) = request.kind {
                return run(kind);
            }
            // A snippet without a kind is checked as an effect and as a trigger; the reading with
            // fewer errors and unresolved commands is the one the author meant.
            let effect = run(Kind::Effect)?;
            let trigger = run(Kind::Trigger)?;
            let misses = |checked: &Value| -> u64 {
                checked["findings"].as_array().map_or(0, |f| f.iter().filter(|x| x["status"] == "error").count() as u64) * 100_000
                    + checked["unresolvedCount"].as_u64().unwrap_or(0)
            };
            return Ok(if misses(&trigger) < misses(&effect) { trigger } else { effect });
        };
        let file: FileRef = match &self.derived {
            Some(derived) => match derived.select_file(path) {
                Ok(file) => file,
                Err(error) => {
                    let Some(extra) = crate::patterns::locate_patterns(self.view, path) else { return Err(error) };
                    let rescanned = Derived::scan(self.view, self.config, &extra)?;
                    let file = rescanned.select_file(path)?;
                    self.derived = Some(rescanned);
                    file
                }
            },
            None => {
                let (derived, file) = scan_for(self.view, self.config, path)?;
                self.derived = Some(derived);
                file
            }
        };
        let derived = self.derived.as_ref().expect("scanned above");
        let docs = &self.docs[request.documentation];
        let catalogs = docs.catalogs(derived.implicit_triggers());
        let rules = (request.rules && needs_rules(&file.relative, &file.bytes)).then(|| rule_findings(self.view, &file.relative));
        let context = FileContext { path: file.display.clone(), relative: file.relative.clone(), derived, rules };
        check_script(&Check { request, kind: None, catalogs: &catalogs, docs, file: Some(&context), bytes: Some(&file.bytes), identifiers: Some(derived) })
    }
}

fn closure_message(closure: &Value) -> String {
    format!(
        "Closure {}: {} resolved, {} unresolved, {} unknown references in {} sources",
        closure["verdict"].as_str().unwrap_or(""),
        closure["totals"]["resolved"],
        closure["totals"]["unresolved"],
        closure["totals"]["unknown"],
        closure["sources"]
    )
}

/// The whole `hoi4.script_validate` answer.
pub fn script_validate_tool(view: &View, config: &Config, arguments: &Value) -> ToolResult<Value> {
    let request = ValidateRequest::from_value(arguments)?;
    let data = Validator::new(view, config).validate(&request)?;
    let valid = &data["valid"];
    let reasons: Vec<String> = data["partialReasons"].as_array().map(|r| r.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let reason_text = if reasons.is_empty() { "coverage is unresolved".to_string() } else { reasons.join("; ") };
    let mut result = service_result(&view.id, data.clone());
    result["code"] = json!(if valid.is_null() { "SCRIPT_CHECK_PARTIAL" } else { "SCRIPT_CHECKED" });
    let closure = data.get("closure");
    let message = match closure {
        Some(closure) => format!("{}{}", closure_message(closure), if valid.is_null() { format!("; partial: {reason_text}") } else { String::new() }),
        None if *valid == json!(true) => "Syntax, native command kinds and declared scopes match the selected documentation".to_string(),
        None if *valid == json!(false) => "Script checks found an error".to_string(),
        None => format!("Script checks are partial: {reason_text}"),
    };
    result["validation"] = json!({
        "passed": *valid == json!(true),
        "checks": [{ "id": if closure.is_some() { "mod-closure" } else { "script-command-checks" }, "passed": *valid == json!(true), "message": message }],
    });
    let mut diagnostics: Vec<Value> = Vec::new();
    for kind in closure.and_then(|c| c["kinds"].as_array()).into_iter().flatten() {
        let unresolved = kind["unresolved"].as_u64().unwrap_or(0);
        let unknown = kind["unknown"].as_u64().unwrap_or(0);
        if unresolved == 0 && unknown == 0 {
            continue;
        }
        diagnostics.push(json!({
            "code": if unresolved > 0 { "CLOSURE_UNRESOLVED_REFERENCES" } else { "CLOSURE_UNKNOWN_REFERENCES" },
            "severity": if unresolved > 0 { "error" } else { "warning" },
            "category": "reference",
            "message": format!("{}: {} resolved, {unresolved} unresolved, {unknown} unknown", kind["kind"].as_str().unwrap_or(""), kind["resolved"]),
            "details": { "kind": kind["kind"], "resolved": kind["resolved"], "unresolved": unresolved, "unknown": unknown },
        }));
    }
    for finding in data["findings"].as_array().into_iter().flatten().filter(|f| f["status"] != "supported").take(20) {
        diagnostics.push(json!({
            "code": finding["code"],
            "severity": if finding["status"] == "error" { "error" } else { "warning" },
            "category": "validation",
            "message": finding["message"],
            "details": { "command": finding["command"], "kind": finding["kind"], "scope": finding["scope"], "line": finding["line"], "column": finding["column"] },
        }));
    }
    diagnostics.truncate(20);
    while diagnostics.len() > 1 && serde_json::to_string(&diagnostics).map_or(0, |s| s.len()) > 4096 {
        diagnostics.pop();
    }
    result["diagnostics"] = Value::Array(diagnostics);
    Ok(result)
}
