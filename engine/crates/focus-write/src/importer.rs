//! Focus tree and continuous-focus palette import: Clausewitz source to plans.
//!
//! Ported from `src/hoi4_agent_tools/focus/importer.ts`. Reads through
//! `hoi4_engine::symbol_index::reader`, the Rust port of the TypeScript source parser, so every
//! node has the TypeScript span and every location the TypeScript line, column and UTF-16 offset.

use std::collections::HashSet;

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation, SourcePosition};
use hoi4_engine::symbol_index::reader::{self, Assignment, Block, Document, Entry, Value};
use hoi4_engine::symbol_index::records::Positions;

use crate::model::*;
use crate::native_effects::is_native_effect_key;

const KNOWN_TREE_KEYS: &[&str] = &["id", "country", "default", "focus", "shared_focus", "continuous_focus_position", "initial_show_position"];

const KNOWN_FOCUS_KEYS: &[&str] = &[
    "id",
    "icon",
    "prerequisite",
    "mutually_exclusive",
    "x",
    "y",
    "relative_position_id",
    "cost",
    "available",
    "bypass",
    "allow_branch",
    "search_filters",
    "ai_will_do",
    "completion_reward",
    // Legacy planner markers are read for migration diagnostics but never re-emitted.
    "hidden",
    "crisis",
    "continuous",
];

const KNOWN_CONTINUOUS_PALETTE_KEYS: &[&str] = &["id", "country", "default", "reset_on_civilwar", "position", "focus"];

const KNOWN_CONTINUOUS_FOCUS_KEYS: &[&str] = &["id", "icon"];

struct ReferenceEffect {
    kind: &'static str,
    fields: &'static [&'static str],
    block_scalars: bool,
}

fn reference_effect(key: &str) -> Option<ReferenceEffect> {
    let (kind, fields, block_scalars): (&'static str, &'static [&'static str], bool) = match key {
        "activate_decision" => ("decision", &["decision", "id"], false),
        "activate_mission" => ("decision", &["mission", "decision", "id"], false),
        "activate_mission_tooltip" => ("decision", &["mission", "decision", "id"], false),
        "activate_targeted_decision" => ("decision", &["decision"], false),
        "add_days_mission_timeout" => ("decision", &["mission"], false),
        "remove_decision" => ("decision", &["decision", "id"], false),
        "remove_decision_on_cooldown" => ("decision", &["decision", "id"], false),
        "remove_mission" => ("decision", &["mission", "decision", "id"], false),
        "remove_targeted_decision" => ("decision", &["decision"], false),
        "unlock_decision_tooltip" => ("decision", &["decision"], false),
        "unlock_decision_category_tooltip" => ("decision_category", &["category", "id"], false),
        "country_event" | "news_event" | "state_event" | "unit_leader_event" | "operative_leader_event" => ("event", &["id"], false),
        "add_ideas" | "remove_ideas" => ("idea", &["id", "idea"], true),
        "add_timed_idea" | "modify_timed_idea" => ("idea", &["idea"], false),
        "show_ideas_tooltip" => ("idea", &["idea", "id"], false),
        "swap_ideas" => ("idea", &["add_idea", "remove_idea"], false),
        "recruit_character" | "promote_character" | "retire_character" => ("leader", &["character", "id"], false),
        _ => return None,
    };
    Some(ReferenceEffect { kind, fields, block_scalars })
}

fn is_effect_container_key(key: &str) -> bool {
    matches!(
        key,
        "create_dynamic_country"
            | "custom_override_tooltip"
            | "effect_tooltip"
            | "else"
            | "else_if"
            | "for_each_loop"
            | "for_each_scope_loop"
            | "for_loop_effect"
            | "hidden_effect"
            | "if"
            | "party_leader"
            | "random"
            | "random_list"
            | "while_loop_effect"
    )
}

fn is_effect_container_control(key: &str) -> bool {
    matches!(
        key,
        "add"
            | "array"
            | "break"
            | "chance"
            | "compare"
            | "copy_tag"
            | "count"
            | "display_individual_scopes"
            | "end"
            | "include_invisible"
            | "index"
            | "limit"
            | "max"
            | "min"
            | "modifier"
            | "order_by"
            | "position"
            | "prioritize"
            | "random_select_amount"
            | "seed"
            | "start"
            | "original_tag"
            | "tooltip"
            | "trigger"
            | "value"
    )
}

fn is_scope_key_word(key: &str) -> bool {
    matches!(
        key,
        "capital_scope" | "controller" | "faction_leader" | "host" | "occupied" | "occupied_country" | "original_country" | "overlord" | "owner" | "target"
    )
}

/// The reference identifiers of the game and the mod, by kind (`FocusReferenceCatalog`).
#[derive(Clone, Debug, Default)]
pub struct ReferenceCatalog {
    pub decision: HashSet<String>,
    pub decision_category: HashSet<String>,
    pub event: HashSet<String>,
    pub idea: HashSet<String>,
    pub leader: HashSet<String>,
    pub formable: HashSet<String>,
    pub helper: HashSet<String>,
}

#[derive(Clone, Copy, Default)]
pub struct FocusImportOptions<'a> {
    pub references: Option<&'a ReferenceCatalog>,
    /// Effect names the installed game documents; later patches add effects the built-in list lacks.
    pub native_effects: Option<&'a HashSet<String>>,
}

impl FocusImportOptions<'_> {
    fn has_native(&self, key: &str) -> bool {
        is_native_effect_key(key) || self.native_effects.is_some_and(|set| set.contains(key))
    }

    fn catalog_has(&self, kind: &str, target: &str) -> bool {
        let Some(catalog) = self.references else { return false };
        match kind {
            "formable" => catalog.formable.contains(target),
            "decision" => catalog.decision.contains(target),
            "helper" => catalog.helper.contains(target),
            "leader" => catalog.leader.contains(target),
            _ => false,
        }
    }
}

fn is_formable_decision(target: &str, options: &FocusImportOptions) -> bool {
    if options.catalog_has("formable", target) {
        return true;
    }
    if options.catalog_has("decision", target) {
        return false;
    }
    let lower = target.to_ascii_lowercase();
    lower.starts_with("form_") || lower.contains("formable") || lower.contains("form_country")
}

fn is_effect_container(key: &str, options: &FocusImportOptions) -> bool {
    if is_effect_container_key(key) {
        return true;
    }
    if !options.has_native(key) {
        return false;
    }
    // ^(?:(?:global_)?every|ordered|random)_[a-z0-9_]+$
    let rest = key
        .strip_prefix("global_every_")
        .or_else(|| key.strip_prefix("every_"))
        .or_else(|| key.strip_prefix("ordered_"))
        .or_else(|| key.strip_prefix("random_"));
    rest.is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
}

fn is_tag_word(key: &str) -> bool {
    // ROOT, THIS, PREV, FROM(FROM)*, or [A-Z][A-Z0-9]{2}
    if matches!(key, "ROOT" | "THIS" | "PREV") {
        return true;
    }
    if let Some(mut rest) = key.strip_prefix("FROM") {
        while let Some(next) = rest.strip_prefix("FROM") {
            rest = next;
        }
        if rest.is_empty() {
            return true;
        }
    }
    let bytes = key.as_bytes();
    bytes.len() == 3 && bytes[0].is_ascii_uppercase() && bytes[1..].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_scope_key(key: &str, options: &FocusImportOptions) -> bool {
    let normalized = key.to_lowercase();
    if options.catalog_has("leader", key) || is_scope_key_word(&normalized) {
        return true;
    }
    if !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if is_tag_word(key) {
        return true;
    }
    // ^(?:array|character|country|division|event_target|global|global_event_target|mio|operative|province|scope|state|unit_leader|var):[a-z0-9_.-]+$ (case-insensitive)
    if let Some((prefix, rest)) = key.split_once(':') {
        let prefix = prefix.to_ascii_lowercase();
        let known = matches!(
            prefix.as_str(),
            "array"
                | "character"
                | "country"
                | "division"
                | "event_target"
                | "global"
                | "global_event_target"
                | "mio"
                | "operative"
                | "province"
                | "scope"
                | "state"
                | "unit_leader"
                | "var"
        );
        return known && !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    }
    false
}

/// A parsed source with the pieces the importers need.
pub struct Source<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
    pub text: &'a str,
    pub document: &'a Document<'a>,
    pub positions: &'a Positions<'a>,
}

impl Source<'_> {
    pub fn location(&self, start: u32, end: u32, symbol: Option<&str>) -> SourceLocation {
        let [sl, sc, so] = self.positions.position(start);
        let [el, ec, eo] = self.positions.position(end);
        SourceLocation {
            path: self.path.to_string(),
            start: SourcePosition { line: sl, column: sc, offset: so },
            end: SourcePosition { line: el, column: ec, offset: eo },
            symbol: symbol.map(str::to_string),
        }
    }

    fn raw_text(&self, start: u32, end: u32) -> String {
        self.text.get(start as usize..end as usize).unwrap_or("").to_string()
    }

    /// The reader's diagnostics as TypeScript diagnostics (`document.diagnostics`).
    pub fn document_diagnostics(&self) -> Vec<Diagnostic> {
        self.document.diagnostics.retained().iter().filter_map(|d| serde_json::from_value(self.positions.diagnostic(self.path, d)).ok()).collect()
    }
}

fn entry_span(entry: &Entry) -> (u32, u32) {
    match entry {
        Entry::Scalar(s) => (s.start, s.end),
        Entry::Assignment(a) => (a.key.start, a.end()),
        Entry::Block(b) => (b.start, b.end),
    }
}

fn assigns<'b, 'a>(block: &'b Block<'a>, key: &'b str) -> impl Iterator<Item = &'b Assignment<'a>> {
    block.assignments().filter(move |a| a.key.value == key)
}

fn all_assignments<'b, 'a>(block: &'b Block<'a>) -> impl Iterator<Item = &'b Assignment<'a>> {
    block.assignments()
}

fn assignment_blocks<'b, 'a>(block: &'b Block<'a>, key: &'b str) -> Vec<(&'b Assignment<'a>, &'b Block<'a>)> {
    assigns(block, key)
        .filter_map(|a| match &a.value {
            Value::Block(b) => Some((a, b)),
            Value::Scalar(_) => None,
        })
        .collect()
}

fn first_assignment_block<'b, 'a>(block: &'b Block<'a>, key: &'b str) -> Option<(&'b Assignment<'a>, &'b Block<'a>)> {
    assignment_blocks(block, key).into_iter().next()
}

fn sorted_unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut set: Vec<String> = values.into_iter().collect::<HashSet<_>>().into_iter().collect();
    set.sort_by(|a, b| compare_code_units(a, b));
    set
}

fn focus_references(block: &Block) -> Vec<String> {
    fn walk(current: &Block, references: &mut Vec<String>) {
        for assignment in current.assignments() {
            if assignment.key.value == "has_completed_focus" || assignment.key.value == "focus" {
                if let Value::Scalar(s) = &assignment.value {
                    references.push(s.value.to_string());
                }
            }
            if let Value::Block(b) = &assignment.value {
                walk(b, references);
            }
        }
    }
    let mut references = Vec::new();
    walk(block, &mut references);
    sorted_unique(references)
}

fn raw_block(source: &Source, block: &Block) -> RawClausewitzBlock {
    RawClausewitzBlock {
        text: source.raw_text(block.start, block.end),
        referenced_focus_ids: focus_references(block),
        source_location: Some(source.location(block.start, block.end, None)),
    }
}

fn passthrough_entry(source: &Source, entry: &Entry, order: u32) -> RawPassthroughEntry {
    let (start, end) = entry_span(entry);
    let (kind, key) = match entry {
        Entry::Scalar(_) => (RawEntryKind::Scalar, None),
        Entry::Assignment(a) => (RawEntryKind::Assignment, Some(a.key.value.to_string())),
        Entry::Block(_) => (RawEntryKind::Block, None),
    };
    RawPassthroughEntry { kind, key, order, text: source.raw_text(start, end), source_location: Some(source.location(start, end, None)) }
}

/// `^-?(?:\d+|\d*\.\d+)$`.
fn is_plain_number(value: &str) -> bool {
    let body = value.strip_prefix('-').unwrap_or(value);
    if body.is_empty() {
        return false;
    }
    match body.split_once('.') {
        None => body.bytes().all(|b| b.is_ascii_digit()),
        Some((whole, fraction)) => whole.bytes().all(|b| b.is_ascii_digit()) && !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit()),
    }
}

fn scalar_number(block: &Block, key: &str) -> Option<f64> {
    let value = block.first_scalar(key)?.value.as_ref();
    if !is_plain_number(value) {
        return None;
    }
    value.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// A coordinate as an integer: the plan model stores grid coordinates as integers.
fn scalar_grid(block: &Block, key: &str) -> Option<i64> {
    scalar_number(block, key).map(|n| n as i64)
}

/// `^@[A-Za-z_][A-Za-z0-9_]*$`.
fn is_cost_constant(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('@') else { return false };
    let mut bytes = rest.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_alphabetic() || first == b'_' => bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        _ => false,
    }
}

fn focus_cost(block: &Block) -> Option<FocusCost> {
    let value = block.first_scalar("cost")?.value.as_ref();
    if value.chars().count() <= 256 && is_cost_constant(value) {
        return Some(FocusCost::Constant(value.to_string()));
    }
    if !is_plain_number(value) {
        return None;
    }
    value.parse::<f64>().ok().filter(|n| n.is_finite()).map(FocusCost::Number)
}

fn scalar_boolean(block: &Block, key: &str) -> Option<bool> {
    let value = block.first_scalar(key)?.value.to_lowercase();
    match value.as_str() {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}

fn block_scalars(block: &Block) -> Vec<String> {
    block.scalars().map(|s| s.value.to_string()).collect()
}

fn prerequisite_groups(source: &Source, block: &Block) -> Vec<FocusPrerequisiteGroup> {
    assignment_blocks(block, "prerequisite")
        .into_iter()
        .map(|(assignment, prerequisite)| FocusPrerequisiteGroup {
            operator: "or".into(),
            focus_ids: assigns(prerequisite, "focus")
                .filter_map(|a| match &a.value {
                    Value::Scalar(s) => Some(s.value.to_string()),
                    Value::Block(_) => None,
                })
                .collect(),
            raw_passthrough: prerequisite
                .entries
                .iter()
                .enumerate()
                .filter_map(|(order, entry)| {
                    if let Entry::Assignment(a) = entry {
                        if a.key.value == "focus" && matches!(a.value, Value::Scalar(_)) {
                            return None;
                        }
                    }
                    Some(passthrough_entry(source, entry, order as u32))
                })
                .collect(),
            source_location: Some(source.location(assignment.key.start, assignment.end(), None)),
        })
        .collect()
}

fn mutual_exclusions(block: &Block) -> Vec<String> {
    let values = assignment_blocks(block, "mutually_exclusive").into_iter().flat_map(|(_, exclusion)| {
        assigns(exclusion, "focus")
            .filter_map(|a| match &a.value {
                Value::Scalar(s) => Some(s.value.to_string()),
                Value::Block(_) => None,
            })
            .collect::<Vec<_>>()
    });
    sorted_unique(values)
}

fn icon_definitions(source: &Source, block: &Block) -> Vec<FocusIcon> {
    assigns(block, "icon")
        .filter_map(|assignment| match &assignment.value {
            Value::Scalar(s) => Some(FocusIcon::Static {
                sprite: s.value.to_string(),
                source_location: Some(source.location(assignment.key.start, assignment.end(), Some(&s.value))),
            }),
            Value::Block(inner) => {
                let value = inner.first_scalar("value")?;
                let trigger = first_assignment_block(inner, "trigger").map(|(_, b)| b);
                Some(FocusIcon::Dynamic {
                    sprite: value.value.to_string(),
                    trigger: trigger.map(|b| raw_block(source, b)),
                    source_location: Some(source.location(assignment.key.start, assignment.end(), Some(&value.value))),
                })
            }
        })
        .collect()
}

struct RouteLockPredicates {
    required: Vec<String>,
    excluded: Vec<String>,
    impossible: bool,
}

fn route_lock_predicates(block: &Block) -> Option<RouteLockPredicates> {
    let mut required = Vec::new();
    let mut excluded = Vec::new();
    let mut impossible = false;
    for entry in &block.entries {
        let Entry::Assignment(entry) = entry else { return None };
        match (entry.key.value.as_ref(), &entry.value) {
            ("has_completed_focus", Value::Scalar(s)) => {
                required.push(s.value.to_string());
            }
            ("always", Value::Scalar(s)) => {
                let lower = s.value.to_lowercase();
                if ["no", "false", "0"].contains(&lower.as_str()) {
                    impossible = true;
                } else if !["yes", "true", "1"].contains(&lower.as_str()) {
                    return None;
                }
            }
            ("NOT", Value::Block(nested)) => {
                if nested.entries.is_empty() {
                    return None;
                }
                for candidate in &nested.entries {
                    match candidate {
                        Entry::Assignment(a) if a.key.value == "has_completed_focus" => match &a.value {
                            Value::Scalar(s) => excluded.push(s.value.to_string()),
                            Value::Block(_) => return None,
                        },
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    Some(RouteLockPredicates { required: sorted_unique(required), excluded: sorted_unique(excluded), impossible })
}

fn structured_route_lock(source: &Source, focus_id: &str, field: &str, assignment: &Assignment, block: &Block) -> Option<FocusRouteLock> {
    let mut mode = "all";
    let mut predicate_block = block;
    if block.entries.len() == 1 {
        if let Entry::Assignment(entry) = &block.entries[0] {
            if entry.key.value == "OR" || entry.key.value == "AND" {
                if let Value::Block(inner) = &entry.value {
                    mode = if entry.key.value == "OR" { "any" } else { "all" };
                    predicate_block = inner;
                }
            }
        }
    }
    let predicates = route_lock_predicates(predicate_block)?;
    if predicates.required.is_empty() && predicates.excluded.is_empty() && !predicates.impossible {
        return None;
    }
    Some(FocusRouteLock {
        id: format!("{focus_id}:{field}"),
        field: Some(field.to_string()),
        mode: mode.to_string(),
        required_focus_ids: predicates.required,
        excluded_focus_ids: predicates.excluded,
        always_impossible: predicates.impossible.then_some(true),
        source_location: Some(source.location(assignment.key.start, assignment.end(), Some(focus_id))),
    })
}

fn reference_targets(assignment: &Assignment, specification: &ReferenceEffect) -> Vec<String> {
    let block = match &assignment.value {
        Value::Scalar(s) => return vec![s.value.to_string()],
        Value::Block(block) => block,
    };
    let mut targets = if specification.block_scalars { block_scalars(block) } else { Vec::new() };
    for field in specification.fields {
        for candidate in assigns(block, field) {
            if let Value::Scalar(s) = &candidate.value {
                targets.push(s.value.to_string());
            }
        }
    }
    let mut seen = HashSet::new();
    targets.retain(|target| seen.insert(target.clone()));
    targets
}

struct LinkWalker<'s, 'o> {
    source: &'s Source<'s>,
    options: &'s FocusImportOptions<'o>,
    links: Vec<FocusReferenceLink>,
}

impl LinkWalker<'_, '_> {
    fn record_reference(&mut self, assignment: &Assignment, specification: &ReferenceEffect) {
        for target in reference_targets(assignment, specification) {
            let kind = if specification.kind == "decision" && is_formable_decision(&target, self.options) { "formable" } else { specification.kind };
            let location = self.source.location(assignment.key.start, assignment.end(), Some(&target));
            self.links.push(FocusReferenceLink { kind: kind.to_string(), target, source_location: Some(location) });
        }
    }

    fn helper_link(&mut self, assignment: &Assignment, key: &str) {
        self.links.push(FocusReferenceLink {
            kind: "helper".into(),
            target: key.to_string(),
            source_location: Some(self.source.location(assignment.key.start, assignment.end(), Some(key))),
        });
    }

    fn effect_assignment(&mut self, assignment: &Assignment, container_controls: bool) {
        let key = assignment.key.value.as_ref();
        let normalized = key.to_lowercase();
        if container_controls && is_effect_container_control(&normalized) {
            return;
        }
        if let Some(reference) = reference_effect(&normalized) {
            self.record_reference(assignment, &reference);
            if let Value::Block(block) = &assignment.value {
                for nested in all_assignments(block) {
                    if matches!(nested.value, Value::Block(_)) && is_effect_container(&nested.key.value.to_lowercase(), self.options) {
                        self.effect_assignment(nested, false);
                    }
                }
            }
            return;
        }
        let known_helper = self.options.catalog_has("helper", key);
        if known_helper && !is_effect_container_key(&normalized) && !self.options.has_native(&normalized) {
            self.helper_link(assignment, key);
            return;
        }
        if is_effect_container(&normalized, self.options) {
            let Value::Block(block) = &assignment.value else { return };
            if normalized == "random_list" {
                for weighted in all_assignments(block) {
                    if let Value::Block(inner) = &weighted.value {
                        if !["log", "seed"].contains(&weighted.key.value.to_lowercase().as_str()) {
                            self.effect_walk(inner, true);
                        }
                    }
                }
            } else {
                self.effect_walk(block, true);
            }
            return;
        }
        if self.options.has_native(&normalized) {
            return;
        }
        if let Value::Block(block) = &assignment.value {
            if is_scope_key(key, self.options) {
                self.effect_walk(block, false);
                return;
            }
        }
        self.helper_link(assignment, key);
    }

    fn effect_walk(&mut self, current: &Block, container_controls: bool) {
        for assignment in all_assignments(current) {
            self.effect_assignment(assignment, container_controls);
        }
    }
}

fn reference_links(source: &Source, block: &Block, options: &FocusImportOptions) -> Vec<FocusReferenceLink> {
    let mut walker = LinkWalker { source, options, links: Vec::new() };
    walker.effect_walk(block, false);
    let mut seen: HashSet<(String, String)> = HashSet::new();
    walker.links.into_iter().filter(|link| seen.insert((link.kind.clone(), link.target.clone()))).collect()
}

fn ai_metadata(source: &Source, block: &Block) -> FocusAiMetadata {
    let ai_block = first_assignment_block(block, "ai_will_do").map(|(_, b)| b);
    FocusAiMetadata { raw: ai_block.map(|b| raw_block(source, b)), major_route: false, strategy_ids: Vec::new() }
}

fn diagnostic(code: &str, severity: Severity, message: impl Into<String>, location: Option<SourceLocation>) -> Diagnostic {
    let mut d = Diagnostic::new(code, severity, Category::Syntax, message);
    d.location = location;
    d
}

fn import_focus(
    source: &Source,
    assignment: &Assignment,
    diagnostics: &mut Vec<Diagnostic>,
    ordinal: usize,
    options: &FocusImportOptions,
) -> Option<FocusNodePlan> {
    let Value::Block(block) = &assignment.value else { return None };
    let id_node = block.first_scalar("id");
    let id = id_node.map_or_else(|| format!("__missing_focus_{}", ordinal + 1), |s| s.value.to_string());
    if id_node.is_none() {
        diagnostics.push(diagnostic(
            "FOCUS_ID_MISSING",
            Severity::Error,
            "Focus block is missing an id",
            Some(source.location(assignment.key.start, assignment.end(), None)),
        ));
    }
    let prerequisites = prerequisite_groups(source, block);
    let relative = block.first_scalar("relative_position_id");
    let x = scalar_grid(block, "x");
    let y = scalar_grid(block, "y");
    let position = if let Some(relative) = relative {
        FocusPosition::Relative { x: x.unwrap_or(0), y: y.unwrap_or(0), relative_to: relative.value.to_string(), pinned: false }
    } else if x.is_some() || y.is_some() {
        FocusPosition::Fixed { x: x.unwrap_or(0), y: y.unwrap_or(0), pinned: false }
    } else {
        FocusPosition::Auto { pinned: false, preferred_x: None, preferred_y: None }
    };
    let allow_branch_entry = first_assignment_block(block, "allow_branch");
    let availability_entry = first_assignment_block(block, "available");
    let allow_branch = allow_branch_entry.map(|(_, b)| b);
    let availability = availability_entry.map(|(_, b)| b);
    let bypass = first_assignment_block(block, "bypass").map(|(_, b)| b);
    let completion_reward = first_assignment_block(block, "completion_reward").map(|(_, b)| b);
    let cost = focus_cost(block);
    let hidden = scalar_boolean(block, "hidden") == Some(true);
    let crisis = scalar_boolean(block, "crisis") == Some(true);
    for marker_name in ["hidden", "crisis", "continuous"] {
        let Some(marker) = assigns(block, marker_name).next() else { continue };
        let is_continuous = marker_name == "continuous";
        diagnostics.push(diagnostic(
            if is_continuous { "FOCUS_INVALID_CONTINUOUS_MARKER" } else { "FOCUS_INVALID_VISIBILITY_MARKER" },
            Severity::Warning,
            if is_continuous {
                "continuous is not a national-focus field; define the focus inside common/continuous_focus instead".to_string()
            } else {
                format!("{marker_name} is planner metadata, not a national-focus field; use allow_branch plus a planning sidecar")
            },
            Some(source.location(marker.key.start, marker.end(), Some(&id))),
        ));
    }
    let focus_ids_count: usize = prerequisites.iter().map(|group| group.focus_ids.len()).sum();
    let filters: Vec<String> = assignment_blocks(block, "search_filters").into_iter().flat_map(|(_, filter_block)| block_scalars(filter_block)).collect();

    let availability_lock = availability_entry.and_then(|(a, b)| structured_route_lock(source, &id, "available", a, b));
    let allow_branch_lock = allow_branch_entry.and_then(|(a, b)| structured_route_lock(source, &id, "allow_branch", a, b));

    let visibility = if hidden {
        FocusVisibility::Hidden
    } else if crisis {
        FocusVisibility::Crisis
    } else if allow_branch.is_none() {
        FocusVisibility::Normal
    } else {
        FocusVisibility::Conditional
    };
    let reveal = allow_branch.map(|allow| FocusReveal {
        kind: "allow_branch".into(),
        references: focus_references(allow),
        description: None,
        trigger: if allow_branch_lock.is_none() { Some(raw_block(source, allow)) } else { None },
    });
    let convergence = prerequisites.len() > 1 || focus_ids_count > 1;
    let (span_start, span_end) = (assignment.key.start, assignment.end());
    Some(FocusNodePlan {
        id: id.clone(),
        label: id.clone(),
        branch_id: None,
        lane_id: None,
        prerequisites: FocusPrerequisites { operator: "and".into(), groups: prerequisites },
        mutually_exclusive: mutual_exclusions(block),
        route_locks: [availability_lock.clone(), allow_branch_lock.clone()].into_iter().flatten().collect(),
        availability: match availability {
            Some(b) if availability_lock.is_none() => Some(raw_block(source, b)),
            _ => None,
        },
        bypass: bypass.map(|b| raw_block(source, b)),
        allow_branch: match allow_branch {
            Some(b) if allow_branch_lock.is_none() => Some(raw_block(source, b)),
            _ => None,
        },
        position,
        visibility,
        reveal,
        convergence,
        shared_support: false,
        icons: icon_definitions(source, block),
        localisation: FocusLocalisation { title_key: id.clone(), description_key: format!("{id}_desc"), working_label: None },
        ai: ai_metadata(source, block),
        filters: sorted_unique(filters),
        links: completion_reward.map_or_else(Vec::new, |reward| reference_links(source, reward, options)),
        cost,
        completion_reward: completion_reward.map(|b| raw_block(source, b)),
        payoff: None,
        terminal_kind: None,
        raw_passthrough: block
            .entries
            .iter()
            .enumerate()
            .filter_map(|(order, entry)| {
                if let Entry::Assignment(a) = entry {
                    if KNOWN_FOCUS_KEYS.contains(&a.key.value.as_ref()) {
                        return None;
                    }
                }
                Some(passthrough_entry(source, entry, order as u32))
            })
            .collect(),
        source_location: Some(source.location(span_start, span_end, Some(&id))),
    })
}

fn country_assignment(source: &Source, tree: &Block) -> Option<FocusCountryAssignment> {
    let (_, country) = first_assignment_block(tree, "country")?;
    fn walk(block: &Block, tags: &mut Vec<String>) {
        for assignment in block.assignments() {
            if assignment.key.value == "tag" || assignment.key.value == "original_tag" {
                if let Value::Scalar(s) = &assignment.value {
                    tags.push(s.value.to_string());
                }
            }
            if let Value::Block(b) = &assignment.value {
                walk(b, tags);
            }
        }
    }
    let mut tags = Vec::new();
    walk(country, &mut tags);
    Some(FocusCountryAssignment { raw: raw_block(source, country), country_tags: sorted_unique(tags) })
}

fn grid_point(block: &Block) -> GridPoint {
    GridPoint { x: scalar_grid(block, "x").unwrap_or(0), y: scalar_grid(block, "y").unwrap_or(0) }
}

fn import_continuous_focus(source: &Source, assignment: &Assignment, diagnostics: &mut Vec<Diagnostic>, ordinal: usize) -> Option<ContinuousFocusDefinition> {
    let Value::Block(block) = &assignment.value else { return None };
    let id_node = block.first_scalar("id");
    let id = id_node.map_or_else(|| format!("__missing_continuous_focus_{}", ordinal + 1), |s| s.value.to_string());
    if id_node.is_none() {
        diagnostics.push(diagnostic(
            "CONTINUOUS_FOCUS_ID_MISSING",
            Severity::Error,
            "Continuous focus block is missing an id",
            Some(source.location(assignment.key.start, assignment.end(), None)),
        ));
    }
    Some(ContinuousFocusDefinition {
        id: id.clone(),
        icons: icon_definitions(source, block),
        localisation: FocusLocalisation { title_key: id.clone(), description_key: format!("{id}_desc"), working_label: None },
        raw_passthrough: block
            .entries
            .iter()
            .enumerate()
            .filter_map(|(order, entry)| match entry {
                Entry::Assignment(a) if KNOWN_CONTINUOUS_FOCUS_KEYS.contains(&a.key.value.as_ref()) => None,
                _ => Some(passthrough_entry(source, entry, order as u32)),
            })
            .collect(),
        source_location: Some(source.location(assignment.key.start, assignment.end(), Some(&id))),
    })
}

fn import_continuous_palette(
    source: &Source,
    assignment: &Assignment,
    diagnostics: &mut Vec<Diagnostic>,
    ordinal: usize,
) -> Option<ContinuousFocusPalettePlan> {
    let Value::Block(block) = &assignment.value else { return None };
    let id_node = block.first_scalar("id");
    let id = id_node.map_or_else(|| format!("__missing_continuous_palette_{}", ordinal + 1), |s| s.value.to_string());
    if id_node.is_none() {
        diagnostics.push(diagnostic(
            "CONTINUOUS_FOCUS_PALETTE_ID_MISSING",
            Severity::Error,
            "continuous_focus_palette is missing an id",
            Some(source.location(assignment.key.start, assignment.end(), None)),
        ));
    }
    let focuses: Vec<ContinuousFocusDefinition> =
        assigns(block, "focus").enumerate().filter_map(|(focus_ordinal, focus)| import_continuous_focus(source, focus, diagnostics, focus_ordinal)).collect();
    let mut plan = ContinuousFocusPalettePlan {
        schema_version: FOCUS_PLAN_SCHEMA_VERSION,
        id: id.clone(),
        country_assignment: country_assignment(source, block),
        default: scalar_boolean(block, "default") == Some(true),
        reset_on_civil_war: scalar_boolean(block, "reset_on_civilwar"),
        position: first_assignment_block(block, "position").map(|(_, b)| grid_point(b)),
        focuses,
        raw_passthrough: block
            .entries
            .iter()
            .enumerate()
            .filter_map(|(order, entry)| match entry {
                Entry::Assignment(a) if KNOWN_CONTINUOUS_PALETTE_KEYS.contains(&a.key.value.as_ref()) => None,
                _ => Some(passthrough_entry(source, entry, order as u32)),
            })
            .collect(),
        provenance: FocusPlanProvenance { source_path: source.path.to_string(), source_hash: sha256_hex(source.bytes), imported_plan_hash: String::new() },
        source_location: Some(source.location(assignment.key.start, assignment.end(), Some(&id))),
    };
    plan.provenance.imported_plan_hash = focus_plan_hash(&plan);
    Some(plan)
}

fn import_tree(
    source: &Source,
    assignment: &Assignment,
    diagnostics: &mut Vec<Diagnostic>,
    ordinal: usize,
    options: &FocusImportOptions,
) -> Option<FocusTreePlan> {
    let Value::Block(tree) = &assignment.value else { return None };
    let id_node = tree.first_scalar("id");
    let id = id_node.map_or_else(|| format!("__missing_focus_tree_{}", ordinal + 1), |s| s.value.to_string());
    if id_node.is_none() {
        diagnostics.push(diagnostic(
            "FOCUS_TREE_ID_MISSING",
            Severity::Error,
            "Focus tree block is missing an id",
            Some(source.location(assignment.key.start, assignment.end(), None)),
        ));
    }
    let focuses: Vec<FocusNodePlan> =
        assigns(tree, "focus").enumerate().filter_map(|(focus_ordinal, focus)| import_focus(source, focus, diagnostics, focus_ordinal, options)).collect();
    let mut entries: Vec<String> = focuses.iter().filter(|focus| focus.prerequisites.groups.is_empty()).map(|focus| focus.id.clone()).collect();
    entries.sort_by(|a, b| compare_code_units(a, b));
    let mut plan = FocusTreePlan {
        schema_version: FOCUS_PLAN_SCHEMA_VERSION,
        id: id.clone(),
        country_assignment: country_assignment(source, tree),
        default: scalar_boolean(tree, "default") == Some(true),
        branch_groups: Vec::new(),
        lane_groups: vec![FocusLaneGroup { id: "default".into(), label: "Default".into(), order: 0, minimum_x: None, maximum_x: None }],
        entry_focus_ids: entries,
        focuses,
        shared_focus_ids: assigns(tree, "shared_focus")
            .filter_map(|a| match &a.value {
                Value::Scalar(s) => Some(s.value.to_string()),
                Value::Block(_) => None,
            })
            .collect(),
        continuous_focus_palette_ids: Vec::new(),
        continuous_focus_ids: Vec::new(),
        continuous_focus_position: first_assignment_block(tree, "continuous_focus_position").map(|(_, b)| grid_point(b)),
        initial_show_position: first_assignment_block(tree, "initial_show_position").map(|(_, b)| raw_block(source, b)),
        runtime_assignment: None,
        raw_passthrough: tree
            .entries
            .iter()
            .enumerate()
            .filter_map(|(order, entry)| {
                if let Entry::Assignment(a) = entry {
                    if KNOWN_TREE_KEYS.contains(&a.key.value.as_ref()) {
                        return None;
                    }
                }
                Some(passthrough_entry(source, entry, order as u32))
            })
            .collect(),
        provenance: FocusPlanProvenance { source_path: source.path.to_string(), source_hash: sha256_hex(source.bytes), imported_plan_hash: String::new() },
        source_location: Some(source.location(assignment.key.start, assignment.end(), Some(&id))),
    };
    plan.provenance.imported_plan_hash = focus_plan_hash(&plan);
    Some(plan)
}

/// `importFocusTrees`.
pub fn import_focus_trees(source: &Source, options: &FocusImportOptions) -> FocusImportResult {
    let mut diagnostics = source.document_diagnostics();
    let plans: Vec<FocusTreePlan> = assigns(&source.document.root, "focus_tree")
        .enumerate()
        .filter_map(|(ordinal, assignment)| import_tree(source, assignment, &mut diagnostics, ordinal, options))
        .collect();
    if plans.is_empty() {
        diagnostics.push(diagnostic("FOCUS_TREE_NOT_FOUND", Severity::Warning, "No focus_tree block was found in the source document", None));
    }
    FocusImportResult { plans, continuous_focus_palettes: Vec::new(), diagnostics }
}

/// `importContinuousFocusPalettes`.
pub fn import_continuous_focus_palettes(source: &Source) -> FocusImportResult {
    let mut diagnostics = source.document_diagnostics();
    let palettes: Vec<ContinuousFocusPalettePlan> = assigns(&source.document.root, "continuous_focus_palette")
        .enumerate()
        .filter_map(|(ordinal, assignment)| import_continuous_palette(source, assignment, &mut diagnostics, ordinal))
        .collect();
    if palettes.is_empty() {
        diagnostics.push(diagnostic(
            "CONTINUOUS_FOCUS_PALETTE_NOT_FOUND",
            Severity::Warning,
            "No continuous_focus_palette block was found in the source document",
            None,
        ));
    }
    FocusImportResult { plans: Vec::new(), continuous_focus_palettes: palettes, diagnostics }
}

/// `linkContinuousFocusPalettes`.
pub fn link_continuous_focus_palettes(plan: &FocusTreePlan, palettes: &[ContinuousFocusPalettePlan]) -> FocusTreePlan {
    let tags: HashSet<&String> = plan.country_assignment.iter().flat_map(|assignment| assignment.country_tags.iter()).collect();
    let matching: Vec<&ContinuousFocusPalettePlan> = palettes
        .iter()
        .filter(|palette| palette.country_assignment.as_ref().is_some_and(|assignment| assignment.country_tags.iter().any(|tag| tags.contains(tag))))
        .collect();
    let selected: Vec<&ContinuousFocusPalettePlan> = if matching.is_empty() { palettes.iter().filter(|palette| palette.default).collect() } else { matching };
    let mut linked = plan.clone();
    linked.continuous_focus_palette_ids = {
        let mut ids: Vec<String> = selected.iter().map(|palette| palette.id.clone()).collect();
        ids.sort_by(|a, b| compare_code_units(a, b));
        ids
    };
    linked.continuous_focus_ids = sorted_unique(selected.iter().flat_map(|palette| palette.focuses.iter().map(|focus| focus.id.clone())));
    linked.provenance.imported_plan_hash = focus_plan_hash(&linked);
    linked
}

/// Parses `bytes` the way the TypeScript reader does and runs `body` on the source.
pub fn with_source<T>(bytes: &[u8], path: &str, body: impl FnOnce(&Source) -> T) -> T {
    let (text, lossy) = reader::decode(bytes);
    let loss = if lossy { reader::windows_1252_loss(bytes) } else { None };
    let document = reader::parse_clausewitz_detailed(&text, bytes.len(), loss.as_ref());
    let positions = Positions::new(&text);
    let source = Source { path, bytes, text: &text, document: &document, positions: &positions };
    body(&source)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = r#"focus_tree = {
	id = test_tree
	country = { factor = 0 modifier = { add = 10 tag = TST } }
	focus = { id = root x = 1 y = 0 cost = 10 icon = GFX_a completion_reward = { country_event = { id = my.1 } add_ideas = idea_a my_helper = yes } }
	focus = {
		id = child
		prerequisite = { focus = root }
		relative_position_id = root
		x = 2
		y = 1
		mutually_exclusive = { focus = other }
		available = { has_completed_focus = root }
		hidden = yes
	}
	focus = { id = other x = 4 y = 1 }
	focus = { x = 0 }
}
"#;

    fn import(text: &str) -> FocusImportResult {
        with_source(text.as_bytes(), "common/national_focus/t.txt", |source| import_focus_trees(source, &FocusImportOptions::default()))
    }

    #[test]
    fn imports_a_tree_with_positions_prerequisites_and_markers() {
        let result = import(TREE);
        assert_eq!(result.plans.len(), 1);
        let plan = &result.plans[0];
        assert_eq!(plan.id, "test_tree");
        assert_eq!(plan.focuses.len(), 4);
        assert_eq!(plan.entry_focus_ids, vec!["__missing_focus_4", "other", "root"]);
        assert_eq!(plan.focuses[0].position, FocusPosition::Fixed { x: 1, y: 0, pinned: false });
        assert_eq!(plan.focuses[0].cost, Some(FocusCost::Number(10.0)));
        let child = &plan.focuses[1];
        assert_eq!(child.position, FocusPosition::Relative { x: 2, y: 1, relative_to: "root".into(), pinned: false });
        assert_eq!(child.prerequisites.groups[0].focus_ids, vec!["root"]);
        assert_eq!(child.mutually_exclusive, vec!["other"]);
        assert_eq!(child.visibility, FocusVisibility::Hidden);
        assert_eq!(child.route_locks.len(), 1);
        assert_eq!(child.route_locks[0].id, "child:available");
        assert!(child.availability.is_none());
        let codes: Vec<&str> = result.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"FOCUS_ID_MISSING"));
        assert!(codes.contains(&"FOCUS_INVALID_VISIBILITY_MARKER"));
    }

    #[test]
    fn reads_reward_references_and_helpers() {
        let result = import(TREE);
        let links = &result.plans[0].focuses[0].links;
        let pairs: Vec<(&str, &str)> = links.iter().map(|l| (l.kind.as_str(), l.target.as_str())).collect();
        assert_eq!(pairs, vec![("event", "my.1"), ("idea", "idea_a"), ("helper", "my_helper")]);
    }

    #[test]
    fn locations_are_one_based_and_symbols_name_the_focus() {
        let result = import(TREE);
        let location = result.plans[0].focuses[0].source_location.as_ref().unwrap();
        assert_eq!(location.start.line, 4);
        assert_eq!(location.symbol.as_deref(), Some("root"));
    }

    #[test]
    fn a_source_without_a_tree_warns_and_a_palette_links_by_tag() {
        let none = import("foo = bar\n");
        assert_eq!(none.diagnostics.last().unwrap().code, "FOCUS_TREE_NOT_FOUND");
        let palettes =
            with_source(b"continuous_focus_palette = { id = p default = yes focus = { id = c icon = GFX_c } }\n", "common/continuous_focus/p.txt", |source| {
                import_continuous_focus_palettes(source)
            });
        assert_eq!(palettes.continuous_focus_palettes.len(), 1);
        let plan = &import(TREE).plans[0];
        let linked = link_continuous_focus_palettes(plan, &palettes.continuous_focus_palettes);
        assert_eq!(linked.continuous_focus_palette_ids, vec!["p"]);
        assert_eq!(linked.continuous_focus_ids, vec!["c"]);
    }

    #[test]
    fn scope_words_and_formable_decisions_are_recognised() {
        let options = FocusImportOptions::default();
        assert!(is_scope_key("ROOT", &options) && is_scope_key("FROMFROM", &options) && is_scope_key("GER", &options));
        assert!(is_scope_key("var:my_var", &options) && is_scope_key("owner", &options) && !is_scope_key("my_helper", &options));
        assert!(is_formable_decision("form_greater_x", &options) && !is_formable_decision("other", &options));
    }
}
