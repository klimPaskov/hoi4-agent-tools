//! The typed script edges of events, focuses, decisions, ideas, technologies, scripted effects and
//! triggers and scripted GUIs, with the dynamic references that cannot be named statically.
//!
//! Ported from `src/hoi4_agent_tools/core/impact-semantic.ts` (`scanImpactSemanticReferences`,
//! `ownerFor`, `staticTarget`, `stateKeyTarget`), commit `ef3d2215`. The engine crate's
//! `symbol_index::semantic` is a port of the same file that keeps only the references to one
//! target and drops the locations; this one keeps every reference and every unresolved one with
//! the TypeScript source location, because the impact graph and its report read them.

use std::cmp::Ordering;

use hoi4_core::canonical::compare_code_units;
use hoi4_core::files::ScannedFile;
use hoi4_engine::symbol_index::SymbolKind as K;
use hoi4_engine::symbol_index::reader::{Assignment, Block, Value, decode, parse_clausewitz};
use hoi4_engine::symbol_index::records::Positions;
use rayon::prelude::*;

use crate::snapshot::{Loc, Ref, Snapshot};

/// `IMPACT_SEMANTIC_MAX_REFERENCES`.
pub const IMPACT_SEMANTIC_MAX_REFERENCES: usize = 1_000_000;

/// A reference whose target cannot be named statically, with the kind it would reach.
#[derive(Clone, Debug)]
pub struct DynamicReference {
    pub file: u32,
    pub loc: Loc,
    pub symbol: String,
    pub reason: String,
    pub to_kind: K,
}

#[derive(Debug, Default)]
pub struct Semantic {
    pub references: Vec<Ref>,
    pub unresolved: Vec<DynamicReference>,
    pub scanned_files: usize,
    pub complete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnerKind {
    Symbol(K),
    OnAction,
}

struct Owner {
    kind: OwnerKind,
    id: String,
}

impl Owner {
    fn is(&self, kinds: &[K]) -> bool {
        matches!(self.kind, OwnerKind::Symbol(kind) if kinds.contains(&kind))
    }
}

const EVENT_KEYS: &[&str] = &["country_event", "news_event", "state_event", "unit_leader_event", "operative_leader_event"];

fn scalar_target(key: &str) -> Option<K> {
    Some(match key {
        "activate_decision" | "remove_decision" | "complete_decision" => K::Decision,
        "add_ideas" | "remove_ideas" | "has_idea" => K::Idea,
        "has_completed_focus" => K::Focus,
        "load_focus_tree" => K::FocusTree,
        "has_tech" => K::Technology,
        "country_event" | "news_event" | "state_event" => K::Event,
        _ => return None,
    })
}

fn state_operation(key: &str) -> Option<(K, &'static str, Option<&'static str>)> {
    Some(match key {
        "set_variable" | "add_to_variable" | "subtract_from_variable" | "multiply_variable" | "divide_variable" => (K::Variable, "variable_write", None),
        "check_variable" | "has_variable" => (K::Variable, "variable_read", None),
        "set_country_flag" | "clr_country_flag" => (K::Flag, "flag_write", Some("country")),
        "has_country_flag" => (K::Flag, "flag_read", Some("country")),
        "set_state_flag" | "clr_state_flag" => (K::Flag, "flag_write", Some("state")),
        "has_state_flag" => (K::Flag, "flag_read", Some("state")),
        "set_global_flag" | "clr_global_flag" => (K::Flag, "flag_write", Some("global")),
        "has_global_flag" => (K::Flag, "flag_read", Some("global")),
        "save_event_target_as" | "save_global_event_target_as" | "clear_global_event_target" => (K::EventTarget, "event_target_write", None),
        "has_event_target" => (K::EventTarget, "event_target_read", None),
        _ => return None,
    })
}

/// `staticTarget`.
fn static_target(value: &str) -> bool {
    let starts = |prefix: &str| value.len() >= prefix.len() && value.is_char_boundary(prefix.len()) && value[..prefix.len()].eq_ignore_ascii_case(prefix);
    !value.is_empty()
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
        && !["event_target:", "scope:", "var:", "constant:"].iter().any(|prefix| starts(prefix))
        && !["ROOT", "FROM", "PREV", "THIS"].iter().any(|word| value.eq_ignore_ascii_case(word))
}

/// `stateKeyTarget`.
fn state_key_target<'b>(value: &'b Value<'_>, kind: K) -> Option<&'b str> {
    match value {
        Value::Scalar(scalar) => Some(&scalar.value),
        Value::Block(_) if kind != K::Variable => None,
        Value::Block(block) => {
            if let Some(explicit) = block.first_scalar("var") {
                return Some(&explicit.value);
            }
            block.assignments().map(|assignment| assignment.key.value.as_ref()).find(|key| !["compare", "value", "tooltip", "var", "value_name"].contains(key))
        }
    }
}

#[derive(Default)]
struct FileFound {
    references: Vec<Ref>,
    unresolved: Vec<DynamicReference>,
}

struct Walker<'a> {
    snapshot: &'a Snapshot,
    file: u32,
    path: &'a str,
    display: &'a str,
    include_on_actions: bool,
    positions: &'a Positions<'a>,
    found: FileFound,
}

impl Walker<'_> {
    fn location(&self, assignment_start: u32, assignment_end: u32) -> Loc {
        let [a, b, c] = self.positions.position(assignment_start);
        let [d, e, f] = self.positions.position(assignment_end);
        [a, b, c, d, e, f]
    }

    fn emit(&mut self, node: &Assignment<'_>, owner: &Owner, to_kind: K, target: &str, reference_kind: &str) {
        self.emit_at(node.key.start, node.end(), owner, to_kind, target, reference_kind);
    }

    fn emit_at(&mut self, start: u32, end: u32, owner: &Owner, to_kind: K, target: &str, reference_kind: &str) {
        let loc = self.location(start, end);
        if !static_target(target) {
            self.found.unresolved.push(DynamicReference {
                file: self.file,
                loc,
                symbol: owner.id.clone(),
                reason: format!("Dynamic {reference_kind} target {target} cannot be resolved statically"),
                to_kind,
            });
            return;
        }
        self.found.references.push(Ref {
            kind: reference_kind.to_string(),
            from: owner.id.clone(),
            to_kind,
            to: target.to_string(),
            file: self.file,
            loc: Some(loc),
        });
    }

    fn owner_for(&self, key: &str, value: &Value<'_>, ancestors: &[&str]) -> Option<Owner> {
        let Value::Block(block) = value else { return None };
        let path = self.path;
        let starts = |prefix: &str| path.starts_with(prefix);
        if self.include_on_actions && starts("common/on_actions/") && ancestors.len() == 1 && ancestors[0] == "on_actions" {
            return Some(Owner { kind: OwnerKind::OnAction, id: key.to_string() });
        }
        let owner: Option<(K, String)> = if starts("events/") && ancestors.is_empty() && EVENT_KEYS.contains(&key) {
            block.first_scalar("id").map(|id| (K::Event, id.value.to_string()))
        } else if key == "focus" {
            block.first_scalar("id").map(|id| {
                let kind = if ancestors.contains(&"continuous_focus_palette") { K::ContinuousFocus } else { K::Focus };
                (kind, id.value.to_string())
            })
        } else if starts("common/decisions/") && !starts("common/decisions/categories/") && ancestors.len() == 1 {
            Some((K::Decision, key.to_string()))
        } else if starts("common/decisions/categories/") && ancestors.is_empty() {
            Some((K::DecisionCategory, key.to_string()))
        } else if starts("common/ideas/") && ancestors.len() == 2 && ancestors[0] == "ideas" {
            Some((K::Idea, key.to_string()))
        } else if starts("common/technologies/") && ancestors.len() == 1 && ancestors[0] == "technologies" {
            Some((K::Technology, key.to_string()))
        } else if starts("common/scripted_effects/") && ancestors.is_empty() {
            Some((K::ScriptedEffect, key.to_string()))
        } else if starts("common/scripted_triggers/") && ancestors.is_empty() {
            Some((K::ScriptedTrigger, key.to_string()))
        } else if starts("common/scripted_guis/") && ancestors.len() == 1 && ancestors[0] == "scripted_gui" {
            Some((K::ScriptedGui, key.to_string()))
        } else {
            None
        };
        let (kind, id) = owner?;
        let active = self.snapshot.index.find(kind, &id)?;
        (active.file == self.file || self.snapshot.path(active.file) == self.display).then_some(Owner { kind: OwnerKind::Symbol(kind), id })
    }

    fn walk<'b>(&mut self, block: &'b Block<'_>, ancestors: &mut Vec<&'b str>, owner: Option<&Owner>) {
        for assignment in block.assignments() {
            let key: &'b str = &assignment.key.value;
            let identified = self.owner_for(key, &assignment.value, ancestors);
            let current = identified.as_ref().or(owner);
            if let Some(identified) = &identified
                && identified.is(&[K::Decision])
                && ancestors.len() == 1
            {
                self.emit(assignment, identified, K::DecisionCategory, ancestors[0], "decision_category_membership");
            }
            if let Some(current) = current
                && identified.is_none()
            {
                self.statement(assignment, ancestors, current);
            }
            if let Value::Block(child) = &assignment.value {
                ancestors.push(key);
                self.walk(child, ancestors, current);
                ancestors.pop();
            }
        }
    }

    fn statement(&mut self, assignment: &Assignment<'_>, ancestors: &[&str], current: &Owner) {
        let key: &str = &assignment.key.value;
        if let Value::Scalar(scalar) = &assignment.value {
            let value: &str = &scalar.value;
            let localisation = (current.is(&[K::Event])
                && (key == "title" || key == "desc" || (key == "name" && ancestors.contains(&"option")) || (key == "text" && ancestors.contains(&"desc"))))
                || key == "custom_effect_tooltip";
            if localisation {
                self.emit(assignment, current, K::Localisation, value, "localisation_key");
            }
            let decision_like = current.is(&[K::Decision, K::DecisionCategory]);
            if (key == "picture" || (key == "icon" && decision_like)) && value.starts_with("GFX_") {
                self.emit(assignment, current, K::Sprite, value, "display_sprite");
            }
            if key == "scripted_gui" && decision_like {
                self.emit(assignment, current, K::ScriptedGui, value, "scripted_gui_binding");
            }
            if current.is(&[K::ScriptedGui]) && key == "parent_window_window" {
                self.emit(assignment, current, K::GuiElement, value, key);
            }
            if current.is(&[K::ScriptedGui]) && key == "parent_scripted_gui" {
                self.emit(assignment, current, K::ScriptedGui, value, key);
            }
        }
        if let Some(name) = key.strip_prefix("event_target:") {
            self.emit(assignment, current, K::EventTarget, name, "event_target_read");
        }
        if let Some((kind, edge, scope)) = state_operation(key) {
            match state_key_target(&assignment.value, kind) {
                None => {
                    let loc = self.location(assignment.key.start, assignment.end());
                    self.found.unresolved.push(DynamicReference {
                        file: self.file,
                        loc,
                        symbol: current.id.clone(),
                        reason: format!("Cannot identify {key} state key"),
                        to_kind: kind,
                    });
                }
                Some(name) => {
                    let named = match scope {
                        Some(scope) => format!("{scope}:{name}"),
                        None => name.to_string(),
                    };
                    self.emit(assignment, current, kind, &named, edge);
                }
            }
        }
        if key == "set_technology"
            && let Value::Block(block) = &assignment.value
        {
            for technology in block.assignments() {
                if technology.key.value != "popup" {
                    self.emit(technology, current, K::Technology, &technology.key.value, "set_technology");
                }
            }
        }
        if let Some(to_kind) = scalar_target(key) {
            match &assignment.value {
                Value::Scalar(scalar) => self.emit(assignment, current, to_kind, &scalar.value, key),
                Value::Block(block) => match block.first_scalar("id").or_else(|| block.first_scalar("decision")) {
                    Some(id) => self.emit(assignment, current, to_kind, &id.value, key),
                    None => {
                        for entry in block.scalars() {
                            self.emit(assignment, current, to_kind, &entry.value, key);
                        }
                    }
                },
            }
        }
        let helper = if self.snapshot.index.find(K::ScriptedEffect, key).is_some() {
            Some(K::ScriptedEffect)
        } else if self.snapshot.index.find(K::ScriptedTrigger, key).is_some() {
            Some(K::ScriptedTrigger)
        } else {
            None
        };
        if let Some(helper) = helper {
            self.emit(assignment, current, helper, key, "scripted_helper_call");
        }
    }
}

fn normalized(file: &ScannedFile) -> String {
    file.relative_path.replace('\\', "/").to_lowercase()
}

/// The directories whose sources the scan reads.
fn scanned(path: &str, include_on_actions: bool) -> bool {
    path.ends_with(".txt")
        && ([
            "events/",
            "common/national_focus/",
            "common/continuous_focus/",
            "common/decisions/",
            "common/ideas/",
            "common/technologies/",
            "common/scripted_effects/",
            "common/scripted_triggers/",
            "common/scripted_guis/",
        ]
        .iter()
        .any(|prefix| path.starts_with(prefix))
            || (include_on_actions && path.starts_with("common/on_actions/")))
}

/// `scanImpactSemanticReferences`.
pub fn scan_semantic_references(snapshot: &Snapshot, max_references: usize, include_on_actions: bool) -> Semantic {
    let mut complete = true;
    let mut work: Vec<(usize, String)> = Vec::new();
    for (position, file) in snapshot.files.iter().enumerate() {
        if file.shadowed_by.is_some() {
            continue;
        }
        let path = normalized(file);
        if !scanned(&path, include_on_actions) {
            continue;
        }
        if snapshot.index.is_source_skipped(position as u32) {
            complete = false;
            continue;
        }
        work.push((position, path));
    }
    let found: Vec<FileFound> = work
        .par_iter()
        .map(|(position, path)| {
            let file = &snapshot.files[*position];
            let (text, lossy) = decode(&file.bytes);
            let document = parse_clausewitz(&text, file.bytes.len(), lossy);
            let positions = Positions::new(&text);
            let mut walker = Walker {
                snapshot,
                file: *position as u32,
                path,
                display: &file.display_path,
                include_on_actions,
                positions: &positions,
                found: FileFound::default(),
            };
            walker.walk(&document.root, &mut Vec::new(), None);
            walker.found
        })
        .collect();
    let mut references: Vec<Ref> = Vec::new();
    let mut unresolved: Vec<DynamicReference> = Vec::new();
    let scanned_files = work.len();
    for file in found {
        for entry in file.unresolved {
            if unresolved.len() < max_references {
                unresolved.push(entry);
            } else {
                complete = false;
            }
        }
        for reference in file.references {
            if references.len() >= max_references {
                complete = false;
            } else {
                references.push(reference);
            }
        }
    }
    references.sort_by(|left, right| {
        let order = compare_code_units(snapshot.path(left.file), snapshot.path(right.file))
            .then_with(|| compare_code_units(&left.from, &right.from))
            .then_with(|| compare_code_units(left.to_kind.as_str(), right.to_kind.as_str()))
            .then_with(|| compare_code_units(&left.to, &right.to))
            .then_with(|| compare_code_units(&left.kind, &right.kind));
        if order == Ordering::Equal { Ordering::Equal } else { order }
    });
    Semantic { references, unresolved, scanned_files, complete }
}
