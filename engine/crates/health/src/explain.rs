//! `hoi4.explain_error`: one `error.log` line to the rule it breaks, where in the source, and the
//! fix.
//!
//! Ported from `src/hoi4_agent_tools/reference/error-explain.ts`, `documented-commands.ts` and the
//! `explainError` handler of `reference/operations.ts` in packet at5-health. The explanations are a
//! reviewed catalogue (`error-explanations.json`, read at build time from the TypeScript
//! reference folder), each written from a message shape the game's own log produced or from the
//! documentation, never guessed.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use hoi4_engine::symbol_index::{Patterns, SymbolIndex, SymbolKind};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::docs;
use crate::errorlog::{category_hint, classify_log_message, locate_log_source, source_layer_of};
use crate::jsre;
use crate::known_mistakes::known_mistake_for_log_message;
use crate::paths::{below, resolve};
use crate::util::{nearest_names, service_result, slice_units};
use crate::view::{Config, ToolError, ToolResult, View};

const CATALOGUE_JSON: &str = include_str!("../../../../src/hoi4_agent_tools/reference/error-explanations.json");

#[derive(Debug, Deserialize)]
struct Entry {
    id: String,
    category: String,
    pattern: String,
    rule: String,
    fix: String,
}

#[derive(Deserialize)]
struct Catalogue {
    explanations: Vec<Entry>,
}

pub struct Explanation {
    pub id: String,
    pub category: String,
    pub regex: Regex,
    rule: String,
    fix: String,
}

/// The reviewed catalogue, compiled once.
pub fn catalogue() -> &'static [Explanation] {
    static ALL: OnceLock<Vec<Explanation>> = OnceLock::new();
    ALL.get_or_init(|| {
        let file: Catalogue = serde_json::from_str(CATALOGUE_JSON).unwrap_or(Catalogue { explanations: Vec::new() });
        file.explanations
            .into_iter()
            .filter_map(|e| jsre::compile(&e.pattern, false).ok().map(|regex| Explanation { id: e.id, category: e.category, regex, rule: e.rule, fix: e.fix }))
            .collect()
    })
}

/// The catalogue entry a log message matches.
pub fn catalogue_match(message: &str) -> Option<&'static Explanation> {
    catalogue().iter().find(|entry| entry.regex.is_match(message))
}

/// Names the documentation lists, by kind, in documentation order.
#[derive(Debug, Default)]
pub struct NameSet {
    pub list: Vec<String>,
    pub set: HashSet<String>,
}

impl NameSet {
    pub fn add(&mut self, name: &str) {
        if self.set.insert(name.to_string()) {
            self.list.push(name.to_string());
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.set.contains(name)
    }
}

#[derive(Debug, Default)]
pub struct DocumentedNames {
    pub effect: NameSet,
    pub trigger: NameSet,
    pub modifier: NameSet,
}

/// Read the names from the `## name` sections of the installed game's documentation. `None` when
/// the workspace has no game documentation.
pub fn documented_names(view: &View) -> ToolResult<Option<DocumentedNames>> {
    let inventory = docs::inventory(view, "game_doc")?;
    let mut names = DocumentedNames::default();
    static HEADING: OnceLock<Regex> = OnceLock::new();
    let heading = HEADING.get_or_init(|| jsre::must(r"^[a-z_][a-z0-9_]{0,255}$", false));
    for section in &inventory.sections {
        let file = section.path.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase();
        let set = match file.as_str() {
            "effects_documentation.md" => &mut names.effect,
            "triggers_documentation.md" => &mut names.trigger,
            "modifiers_documentation.md" => &mut names.modifier,
            _ => continue,
        };
        if heading.is_match(&section.heading) {
            set.add(&section.heading);
        }
    }
    Ok(if names.effect.list.is_empty() && names.trigger.list.is_empty() { None } else { Some(names) })
}

/// Scripted effects and triggers the loaded files define, in index order.
#[derive(Debug, Default)]
pub struct Helpers {
    pub effect: NameSet,
    pub trigger: NameSet,
}

/// The scripted effect and trigger names of every layer (`explainError` of `operations.ts`).
pub fn scripted_helpers(view: &View, config: &Config) -> ToolResult<Helpers> {
    let patterns = Patterns::compile(&["common/scripted_effects/**/*.txt".to_string(), "common/scripted_triggers/**/*.txt".to_string()])
        .map_err(|e| ToolError::new(&e.code, e.message))?;
    let index = SymbolIndex::build(view.roots.clone(), &patterns, config.limits).map_err(|e| ToolError::new(&e.code, e.message))?;
    let mut helpers = Helpers::default();
    for symbol in &index.symbols {
        match symbol.kind {
            SymbolKind::ScriptedEffect => helpers.effect.add(&symbol.id),
            SymbolKind::ScriptedTrigger => helpers.trigger.add(&symbol.id),
            _ => {}
        }
    }
    Ok(helpers)
}

/// The messages of one log line.
#[derive(Debug, Clone)]
pub struct LogPart {
    pub message: String,
    pub file: Option<String>,
    pub line: Option<u64>,
}

/// The messages of one log line. The game wraps parser errors as `Error: "<messages>" in file:
/// "<file>" near line: <n>`, with one or more messages, each ending in its own `near line`.
pub fn split_log_line(raw: &str) -> Vec<LogPart> {
    static HEADER: OnceLock<Regex> = OnceLock::new();
    static WRAPPER: OnceLock<Regex> = OnceLock::new();
    static INNER: OnceLock<Regex> = OnceLock::new();
    static OWN: OnceLock<Regex> = OnceLock::new();
    let header = HEADER.get_or_init(|| jsre::must(r"^\s*\[[^\]]*\](?:\[[^\]]*\])?:\s?", false));
    let wrapper = WRAPPER.get_or_init(|| jsre::must(r#"^Error:\s*"(?<inner>[\s\S]+?)"\s*in file:\s*"(?<file>[^"]+)"\s*near line:\s*(?<line>\d+)\s*$"#, false));
    let inner_pattern = INNER.get_or_init(|| jsre::must(r"[\s\S]*?near line:\s*\d+", false));
    let own = OWN.get_or_init(|| jsre::must(r"near line:\s*(\d+)\s*$", false));
    let stripped = header.replace(raw, "");
    let collapsed = crate::errorlog::collapse_space(&stripped);
    let message = crate::errorlog::js_trim(&collapsed).to_string();
    let Some(wrapped) = wrapper.captures(&message) else {
        return if message.is_empty() { Vec::new() } else { vec![LogPart { message, file: None, line: None }] };
    };
    let file = wrapped["file"].to_string();
    let inner = crate::errorlog::js_trim(&wrapped["inner"]).to_string();
    let wrapper_line: u64 = wrapped["line"].parse().unwrap_or(0);
    let parts: Vec<String> = inner_pattern.find_iter(&inner).map(|m| crate::errorlog::js_trim(m.as_str()).to_string()).collect();
    let messages = if parts.is_empty() { vec![inner] } else { parts };
    messages
        .into_iter()
        .map(|part| {
            let line = own.captures(&part).and_then(|c| c[1].parse().ok()).unwrap_or(wrapper_line);
            LogPart { message: part, file: Some(file.clone()), line: Some(line) }
        })
        .collect()
}

fn fill(template: &str, caps: Option<&regex::Captures<'_>>) -> String {
    static PLACEHOLDER: OnceLock<Regex> = OnceLock::new();
    let re = PLACEHOLDER.get_or_init(|| jsre::must(r"\{([a-z]+)\}", false));
    re.replace_all(template, |found: &regex::Captures<'_>| {
        caps.and_then(|c| c.name(&found[1])).map_or_else(|| found[0].to_string(), |m| m.as_str().to_string())
    })
    .into_owned()
}

const MAX_EXCERPT_LINES: usize = 5;
const MAX_EXCERPT_CHARACTERS: usize = 200;

fn excerpt_of(root: &str, relative_path: &str, line: u64) -> Option<Vec<Value>> {
    let file = resolve(root, relative_path);
    if !below(root, &file) {
        return None;
    }
    let metadata = fs::metadata(Path::new(&file)).ok().filter(|m| m.is_file() && m.len() <= 8 * 1024 * 1024)?;
    let _ = metadata;
    let bytes = fs::read(&file).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let first = line.saturating_sub(2).max(1) as usize;
    let last = lines.len().min(first + MAX_EXCERPT_LINES - 1);
    let mut excerpt = Vec::new();
    for number in first..=last {
        excerpt.push(json!({ "line": number, "text": slice_units(lines[number - 1], MAX_EXCERPT_CHARACTERS) }));
    }
    if excerpt.is_empty() { None } else { Some(excerpt) }
}

fn expected_kind(id: &str) -> Option<&'static str> {
    match id {
        "invalid_effect" | "unknown_effect_type" => Some("effect"),
        "invalid_trigger" | "unknown_trigger_type" => Some("trigger"),
        _ => None,
    }
}

fn is_country_tag(subject: &str) -> bool {
    let b = subject.as_bytes();
    b.len() == 3 && b[0].is_ascii_uppercase() && b[1..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn with_article(word: &str) -> String {
    format!("{} {word}", if word.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" })
}

struct Facts {
    documented_as: Vec<&'static str>,
    defined_by: Vec<&'static str>,
    suggestions: Vec<String>,
}

fn command_facts(name: &str, expected: Option<&str>, documented: Option<&DocumentedNames>, helpers: Option<&Helpers>) -> Option<Facts> {
    let documented = documented?;
    let mut documented_as = Vec::new();
    for (kind, set) in [("effect", &documented.effect), ("trigger", &documented.trigger), ("modifier", &documented.modifier)] {
        if set.contains(name) {
            documented_as.push(kind);
        }
    }
    let mut defined_by = Vec::new();
    if let Some(helpers) = helpers {
        if helpers.effect.contains(name) {
            defined_by.push("scripted_effect");
        }
        if helpers.trigger.contains(name) {
            defined_by.push("scripted_trigger");
        }
    }
    let pool: Vec<&str> = match expected {
        None => documented.effect.list.iter().chain(documented.trigger.list.iter()).map(String::as_str).collect(),
        Some(kind) => {
            let (doc, help) =
                if kind == "effect" { (&documented.effect, helpers.map(|h| &h.effect)) } else { (&documented.trigger, helpers.map(|h| &h.trigger)) };
            doc.list.iter().chain(help.into_iter().flat_map(|h| h.list.iter())).map(String::as_str).collect()
        }
    };
    let close = nearest_names(name, pool, 3, 20_000);
    // A value read as a trigger usually has a `has_` trigger that tests it.
    let prefixed = format!("has_{name}");
    let suggestions = if expected == Some("trigger") && documented.trigger.contains(&prefixed) {
        let mut list = vec![prefixed.clone()];
        list.extend(close.into_iter().filter(|candidate| *candidate != prefixed));
        list.truncate(3);
        list
    } else {
        close
    };
    Some(Facts { documented_as, defined_by, suggestions })
}

/// What the documentation and the loaded files say about the subject, in one sentence.
fn note_for(
    subject: Option<&str>,
    expected: Option<&str>,
    facts: Option<&Facts>,
    layer: Option<&str>,
    documented_known: bool,
    helpers_known: bool,
) -> Option<String> {
    if layer == Some("game") {
        return Some("The game files cause this line, not the mod: it appears without the mod too, unless the mod replaces that file.".to_string());
    }
    let (subject, expected) = (subject?, expected?);
    if is_country_tag(subject) {
        return Some(format!(
            "`{subject}` looks like a country tag: a tag scope works only where the block accepts a scope change, and only for a tag that common/country_tags/ defines."
        ));
    }
    if !documented_known {
        return None;
    }
    let other = if expected == "effect" { "trigger" } else { "effect" };
    let empty = Facts { documented_as: Vec::new(), defined_by: Vec::new(), suggestions: Vec::new() };
    let facts = facts.unwrap_or(&empty);
    if !facts.defined_by.is_empty() {
        return Some(format!(
            "`{subject}` is a scripted helper that a loaded file defines: check that the file defining it loads without errors and that it is used as {}.",
            with_article(expected)
        ));
    }
    if facts.documented_as.contains(&expected) {
        return Some(format!(
            "`{subject}` is a documented {expected}, so the problem is where it is used: a scope it does not support, or a block that does not accept it."
        ));
    }
    if facts.documented_as.contains(&other) {
        return Some(format!("`{subject}` is a documented {other}, not {}: move it to {} block.", with_article(expected), with_article(other)));
    }
    if facts.documented_as.contains(&"modifier") {
        return Some(format!("`{subject}` is a modifier: it belongs in a modifier block, not among {expected}s."));
    }
    Some(if helpers_known {
        format!("The game's documentation does not list `{subject}`, and no loaded file defines it as a scripted {expected}.")
    } else {
        format!("The game's documentation does not list `{subject}`.")
    })
}

fn explain_part(part: &LogPart, view: &View, documented: Option<&DocumentedNames>, helpers: Option<&Helpers>) -> Value {
    static SUBJECT: OnceLock<Regex> = OnceLock::new();
    static SCRIPT_FOLDERS: OnceLock<Regex> = OnceLock::new();
    let subject_re = SUBJECT.get_or_init(|| jsre::must(r"^[A-Za-z_][\w.]*$", false));
    let script_folders = SCRIPT_FOLDERS.get_or_init(|| jsre::must(r"^(?:events|common|history)/", false));
    let matched = catalogue_match(&part.message);
    let caps = matched.and_then(|m| m.regex.captures(&part.message));
    let group = |name: &str| caps.as_ref().and_then(|c| c.name(name)).map(|m| m.as_str().to_string());
    let known = known_mistake_for_log_message(&part.message);
    let mut roots = vec![view.mod_root.clone()];
    roots.extend(view.dependency_roots.iter().cloned());
    if let Some(game) = &view.game_root {
        roots.push(game.clone());
    }
    roots.retain(|r| !r.is_empty());
    let located = if let Some(file) = group("file") {
        locate_log_source(&format!("file: \"{file}\""), &roots)
    } else if let Some(file) = &part.file {
        locate_log_source(&format!("file: \"{file}\""), &roots)
    } else {
        locate_log_source(&part.message, &roots)
    };
    let line = group("line")
        .and_then(|l| l.parse::<f64>().ok())
        .or(part.line.map(|l| l as f64))
        .or(located.as_ref().and_then(|l| l.line).map(|l| l as f64))
        .unwrap_or(f64::NAN);
    let layer = located.as_ref().map(|l| source_layer_of(view, &l.relative_path));
    let mut source: Option<Value> = None;
    let mut source_line: Option<u64> = None;
    if let (Some(located), Some(layer)) = (&located, &layer) {
        let mut object = json!({ "relativePath": slice_units(&located.relative_path, 1024) });
        if line.is_finite() && line > 0.0 {
            object["line"] = json!(line as u64);
            source_line = Some(line as u64);
        }
        object["layer"] = json!(layer.layer);
        source = Some(object);
    }
    let excerpt = match (&source, source_line, layer.as_ref().and_then(|l| l.root.as_ref())) {
        (Some(source), Some(line), Some(root)) => excerpt_of(root, source["relativePath"].as_str().unwrap_or(""), line),
        _ => None,
    };
    if let (Some(source), Some(excerpt)) = (source.as_mut(), excerpt) {
        source["excerpt"] = json!(excerpt);
    }
    let subject = group("name").or_else(|| group("key")).or_else(|| group("tag"));
    let expected = expected_kind(matched.map_or("", |m| m.id.as_str()));
    // A country tag is not a misspelled command, so it gets no command suggestions.
    let facts = match &subject {
        Some(subject) if subject_re.is_match(subject) && !is_country_tag(subject) => command_facts(subject, expected, documented, helpers),
        _ => None,
    };
    let category = matched.map_or_else(
        || classify_log_message("", &part.message),
        |m| match m.category.as_str() {
            "syntax" => "syntax",
            "duplicate" => "duplicate",
            "localisation" => "localisation",
            "effect" => "effect",
            "trigger" => "trigger",
            "scope" => "scope",
            "graphics" => "graphics",
            "interface" => "interface",
            "map" => "map",
            "missing_reference" => "missing_reference",
            _ => "other",
        },
    );
    let source_layer = source.as_ref().and_then(|s| s["layer"].as_str());
    let source_path = source.as_ref().and_then(|s| s["relativePath"].as_str());
    let next = match (source_layer, source_path) {
        (Some("mod"), Some(path)) if script_folders.is_match(path) => Some(json!({ "tool": "hoi4.script_validate", "arguments": { "path": path } })),
        _ => None,
    };
    let note = note_for(subject.as_deref(), expected, facts.as_ref(), source_layer, documented.is_some(), helpers.is_some());
    let mut out = json!({ "message": slice_units(&part.message, 600), "category": category });
    match (matched, known) {
        (Some(entry), _) => {
            out["matched"] = json!("catalogue");
            out["id"] = json!(entry.id);
            out["rule"] = json!(fill(&entry.rule, caps.as_ref()));
            out["fix"] = json!(fill(&entry.fix, caps.as_ref()));
        }
        (None, Some(rule)) => {
            out["matched"] = json!("known_mistake");
            out["id"] = json!(rule.id);
            out["rule"] = json!(rule.mistake);
            out["fix"] = json!(rule.fix);
        }
        (None, None) => {
            out["matched"] = json!("category");
            out["rule"] = json!("No reviewed explanation matches this message; the advice for its category follows.");
            out["fix"] = json!(category_hint(category));
        }
    }
    if let Some(subject) = &subject {
        out["subject"] = json!(slice_units(subject, 256));
    }
    if let Some(facts) = &facts {
        if !facts.documented_as.is_empty() {
            out["documentedAs"] = json!(facts.documented_as);
        }
        if !facts.defined_by.is_empty() {
            out["definedBy"] = json!(facts.defined_by);
        }
        if !facts.suggestions.is_empty() {
            out["suggestions"] = json!(facts.suggestions);
        }
    }
    if let Some(source) = source {
        out["source"] = source;
    }
    if let Some(note) = note {
        out["note"] = json!(note);
    }
    if let Some(next) = next {
        out["next"] = next;
    }
    out
}

/// The `hoi4.explain_error` answer.
pub fn explain_error_tool(view: &View, config: &Config, arguments: &Value) -> ToolResult<Value> {
    let lines: Vec<String> = match arguments.get("lines").and_then(Value::as_array) {
        Some(lines) => lines.iter().filter_map(|l| l.as_str().map(str::to_string)).collect(),
        None => arguments.get("line").and_then(Value::as_str).map(|l| vec![l.to_string()]).unwrap_or_default(),
    };
    let helpers = scripted_helpers(view, config)?;
    let documented = documented_names(view)?;
    let mut explanations: Vec<Value> = Vec::new();
    for raw in &lines {
        for part in split_log_line(raw) {
            if explanations.len() >= 20 {
                break;
            }
            explanations.push(explain_part(&part, view, documented.as_ref(), Some(&helpers)));
        }
    }
    let explained = explanations.iter().filter(|e| e["matched"] != json!("category")).count();
    Ok(service_result(&view.id, json!({ "explanations": explanations, "explained": explained, "catalogue": catalogue().len() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalogue_compiles_in_full() {
        let file: Catalogue = serde_json::from_str(CATALOGUE_JSON).unwrap();
        assert_eq!(catalogue().len(), file.explanations.len());
    }

    #[test]
    fn wrapped_parser_errors_split_into_their_messages() {
        let parts = split_log_line(
            r#"[10:00:00][persistent.cpp:1]: Error: "Unknown effect-type: foo, near line: 4 Unexpected token: }, near line: 6" in file: "events/a.txt" near line: 6"#,
        );
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].line, Some(4));
        assert_eq!(parts[1].line, Some(6));
        assert_eq!(parts[0].file.as_deref(), Some("events/a.txt"));
    }

    #[test]
    fn a_catalogue_message_fills_its_name() {
        let part = LogPart { message: "Invalid effect 'add_stabilty' in events/a.txt line : 4".to_string(), file: None, line: None };
        let view = View {
            id: "w".into(),
            mod_root: "/nonexistent-mod".into(),
            dependency_roots: vec![],
            game_root: None,
            cache_root: "/nonexistent-cache".into(),
            dlc_layers: 0,
            roots: vec![],
            raw_roots: vec![],
            registration_roots: Default::default(),
            script_docs_root: None,
            registration_kind: "mod".into(),
        };
        let out = explain_part(&part, &view, None, None);
        assert_eq!(out["matched"], "catalogue");
        assert_eq!(out["id"], "invalid_effect");
        assert!(out["fix"].as_str().unwrap().contains("add_stabilty"));
    }
}
