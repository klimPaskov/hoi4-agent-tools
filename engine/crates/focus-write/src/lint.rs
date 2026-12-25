//! The focus tree lint: structure, references, route locks, layout and design diagnostics.
//!
//! Ported from `src/hoi4_agent_tools/focus/lint.ts`. The lint reads the shared index through the
//! small `FocusLintIndex` trait, so the scan snapshot of `hoi4_engine::snapshot` plugs in without
//! this module knowing its types.

use std::collections::{BTreeSet, HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation, sort_diagnostics};
use serde_json::{Map, Value, json};

use crate::diagnostic_collector::DiagnosticCollector;
use crate::error::ServiceError;
use crate::geometry::{FocusGeometry, flatten_focus_connector_curve, focus_connector_curve, focus_connector_polylines_intersect, focus_nodes_visibly_overlap};
use crate::importer::ReferenceCatalog;
use crate::layout::layout_focus_tree;
use crate::limits::*;
use crate::model::*;

/// What the lint needs of the workspace index.
pub trait FocusLintIndex {
    /// An active symbol of this kind and identifier exists (`index.find(kind, id)`).
    fn has_symbol(&self, kind: &str, id: &str) -> bool;
    /// A source of this kind was skipped, so the inventory is partial (`hasSkippedSourceForKind`).
    fn has_skipped_source_for_kind(&self, kind: &str) -> bool;
}

#[derive(Default)]
pub struct FocusLintOptions<'a> {
    pub index: Option<&'a dyn FocusLintIndex>,
    pub layout: Option<&'a FocusLayoutResult>,
    pub references: Option<&'a ReferenceCatalog>,
    pub localisation_language: Option<&'a str>,
    pub generic_reward_threshold: Option<usize>,
}

fn collector() -> DiagnosticCollector {
    DiagnosticCollector::new(
        FOCUS_DIAGNOSTIC_MAX,
        "FOCUS_LINT_DIAGNOSTICS_TRUNCATED",
        Category::Layout,
        "Focus lint diagnostics exceeded the fixed global result ceiling",
    )
}

fn note(code: &str, severity: Severity, category: Category, message: String, location: Option<SourceLocation>) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, severity, category, message);
    diagnostic.location = location;
    diagnostic
}

fn with_details(mut diagnostic: Diagnostic, details: Value) -> Diagnostic {
    diagnostic.details = details.as_object().cloned();
    diagnostic
}

pub fn lint_continuous_focus_palette(plan: &ContinuousFocusPalettePlan) -> Vec<Diagnostic> {
    if plan.focuses.len() > FOCUS_GRAPH_MAX_NODES {
        return vec![with_details(
            note(
                "FOCUS_GRAPH_NODE_BUDGET_BLOCKED",
                Severity::Blocker,
                Category::Layout,
                "Continuous focus palette exceeds the fixed traversal node ceiling".into(),
                None,
            ),
            json!({ "nodes": plan.focuses.len(), "maximumNodes": FOCUS_GRAPH_MAX_NODES }),
        )];
    }
    let mut diagnostics = collector();
    let mut seen: HashSet<&str> = HashSet::new();
    for focus in &plan.focuses {
        let location = focus.source_location.clone();
        if seen.contains(focus.id.as_str()) {
            diagnostics.push(note(
                "CONTINUOUS_FOCUS_DUPLICATE_ID",
                Severity::Error,
                Category::Syntax,
                format!("Continuous focus {} is defined more than once in {}", focus.id, plan.id),
                location.clone(),
            ));
        }
        seen.insert(focus.id.as_str());
        if focus.icons.is_empty() {
            diagnostics.push(note(
                "CONTINUOUS_FOCUS_ICON_MISSING",
                Severity::Warning,
                Category::Reference,
                format!("Continuous focus {} has no icon", focus.id),
                location.clone(),
            ));
        }
        if focus.localisation.title_key.is_empty() || focus.localisation.description_key.is_empty() {
            diagnostics.push(note(
                "CONTINUOUS_FOCUS_LOCALISATION_MISSING",
                Severity::Warning,
                Category::Reference,
                format!("Continuous focus {} has incomplete localisation keys", focus.id),
                location,
            ));
        }
    }
    if !plan.default && plan.country_assignment.is_none() {
        diagnostics.push(note(
            "CONTINUOUS_FOCUS_PALETTE_UNASSIGNED",
            Severity::Warning,
            Category::Design,
            format!("Continuous focus palette {} is neither default nor country-assigned", plan.id),
            plan.source_location.clone(),
        ));
    }
    let mut values = diagnostics.values();
    sort_diagnostics(&mut values);
    values
}

fn prerequisite_ids(focus: &FocusNodePlan) -> Vec<&str> {
    focus.prerequisites.groups.iter().flat_map(|group| group.focus_ids.iter().map(String::as_str)).collect()
}

fn visibility_name(visibility: FocusVisibility) -> &'static str {
    match visibility {
        FocusVisibility::Normal => "normal",
        FocusVisibility::Hidden => "hidden",
        FocusVisibility::Crisis => "crisis",
        FocusVisibility::Conditional => "conditional",
    }
}

fn reference_set<'a>(catalog: Option<&'a ReferenceCatalog>, kind: &str) -> Option<&'a HashSet<String>> {
    let catalog = catalog?;
    Some(match kind {
        "decision" => &catalog.decision,
        "decision_category" => &catalog.decision_category,
        "event" => &catalog.event,
        "idea" => &catalog.idea,
        "leader" => &catalog.leader,
        "formable" => &catalog.formable,
        "helper" => &catalog.helper,
        _ => return None,
    })
}

fn reference_symbol_kind(kind: &str) -> &str {
    match kind {
        "helper" => "scripted_effect",
        other => other,
    }
}

struct FocusLintWorkBudget {
    used: u64,
}

impl FocusLintWorkBudget {
    fn spend(&mut self, phase: &str, amount: u64) -> Result<(), ServiceError> {
        if amount > FOCUS_LINT_WORK_MAX - self.used {
            return Err(ServiceError::new("FOCUS_LINT_WORK_BUDGET_BLOCKED", "Focus lint exceeds the fixed transitive and route-analysis work ceiling")
                .with_details(json!({ "phase": phase, "used": self.used, "requested": amount, "maximumWork": FOCUS_LINT_WORK_MAX })));
        }
        self.used += amount;
        Ok(())
    }
}

struct Cycles {
    cycles: Vec<Vec<String>>,
    depth_blocked: bool,
    samples_truncated: bool,
}

type Focuses<'a> = (Vec<&'a FocusNodePlan>, HashMap<&'a str, usize>);

fn graph_cycles<'a>(focuses: &Focuses<'a>, edges: &dyn Fn(&FocusNodePlan) -> Vec<String>, work: &mut FocusLintWorkBudget) -> Result<Cycles, ServiceError> {
    let (list, index) = focuses;
    let mut state: HashMap<String, u8> = HashMap::new();
    let mut path: Vec<String> = Vec::new();
    let mut cycles: Vec<Vec<String>> = Vec::new();
    let mut seen_cycles: HashSet<String> = HashSet::new();
    let mut samples_truncated = false;
    let sorted_targets = |focus: &FocusNodePlan| {
        let mut targets = edges(focus);
        targets.sort_by(|a, b| compare_code_units(a, b));
        targets
    };
    let mut starts: Vec<&str> = list.iter().map(|f| f.id.as_str()).collect();
    starts.sort_by(|a, b| compare_code_units(a, b));
    for start in starts {
        if state.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let Some(&position) = index.get(start) else { continue };
        struct Frame {
            id: String,
            targets: Vec<String>,
            next: usize,
        }
        let mut frames = vec![Frame { id: start.to_string(), targets: sorted_targets(list[position]), next: 0 }];
        state.insert(start.to_string(), 1);
        path.push(start.to_string());
        while let Some(frame) = frames.last_mut() {
            let Some(target) = frame.targets.get(frame.next).cloned() else {
                let finished = frames.pop().expect("a frame");
                path.pop();
                state.insert(finished.id, 2);
                continue;
            };
            frame.next += 1;
            let Some(&target_position) = index.get(target.as_str()) else { continue };
            let target_state = state.get(&target).copied().unwrap_or(0);
            if target_state == 1 {
                // recordCycle
                if cycles.len() >= FOCUS_CYCLE_SAMPLE_MAX {
                    samples_truncated = true;
                    continue;
                }
                work.spend("cycle path selection", path.len() as u64)?;
                let start_at = path.iter().position(|p| *p == target).expect("an open focus is on the path");
                let body: Vec<String> = path[start_at..].to_vec();
                let length = body.len();
                let (mut left, mut right, mut offset) = (0usize, 1usize, 0usize);
                while left < length && right < length && offset < length {
                    work.spend("cycle minimal-rotation comparison", 1)?;
                    let left_value = &body[(left + offset) % length];
                    let right_value = &body[(right + offset) % length];
                    match compare_code_units(left_value, right_value) {
                        std::cmp::Ordering::Equal => {
                            offset += 1;
                            continue;
                        }
                        std::cmp::Ordering::Greater => {
                            left += offset + 1;
                            if left == right {
                                left += 1;
                            }
                        }
                        std::cmp::Ordering::Less => {
                            right += offset + 1;
                            if left == right {
                                right += 1;
                            }
                        }
                    }
                    offset = 0;
                }
                let rotation = left.min(right);
                let mut canonical: Vec<&str> = Vec::new();
                for index_in in 0..length {
                    work.spend("cycle canonical key construction", 1)?;
                    canonical.push(&body[(rotation + index_in) % length]);
                }
                let key = canonical.join("\0");
                if seen_cycles.insert(key) {
                    let mut cycle = body.clone();
                    cycle.push(target.clone());
                    cycles.push(cycle);
                }
                continue;
            }
            if target_state == 2 {
                continue;
            }
            if frames.len() >= FOCUS_GRAPH_MAX_DEPTH {
                return Ok(Cycles { cycles, depth_blocked: true, samples_truncated });
            }
            state.insert(target.clone(), 1);
            path.push(target.clone());
            frames.push(Frame { id: target.clone(), targets: sorted_targets(list[target_position]), next: 0 });
        }
    }
    Ok(Cycles { cycles, depth_blocked: false, samples_truncated })
}

fn ancestor_set(
    focus_id: &str,
    focuses: &Focuses,
    memo: &mut HashMap<String, HashSet<String>>,
    work: &mut FocusLintWorkBudget,
) -> Result<HashSet<String>, ServiceError> {
    if let Some(cached) = memo.get(focus_id) {
        return Ok(cached.clone());
    }
    let (list, index) = focuses;
    let mut seen: HashSet<String> = HashSet::new();
    let mut pending: Vec<String> = vec![focus_id.to_string()];
    while let Some(current) = pending.pop() {
        let Some(&position) = index.get(current.as_str()) else { continue };
        for parent in prerequisite_ids(list[position]) {
            work.spend("ancestor traversal", 1)?;
            if seen.contains(parent) {
                continue;
            }
            seen.insert(parent.to_string());
            match memo.get(parent) {
                None => pending.push(parent.to_string()),
                Some(parent_ancestors) => {
                    for ancestor in parent_ancestors {
                        work.spend("memoized ancestor union", 1)?;
                        seen.insert(ancestor.clone());
                    }
                }
            }
        }
    }
    memo.insert(focus_id.to_string(), seen.clone());
    Ok(seen)
}

/// JavaScript's `\s` and `trim()` set, which differs from Unicode White_Space at U+0085 and U+FEFF.
fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn normalized_reward(focus: &FocusNodePlan) -> Option<String> {
    let text = &focus.completion_reward.as_ref()?.text;
    // Comments run to the end of the line; then whitespace runs collapse to one space.
    let mut without_comments = String::with_capacity(text.len());
    let mut in_comment = false;
    for character in text.chars() {
        if in_comment {
            if character == '\r' || character == '\n' {
                in_comment = false;
                without_comments.push(character);
            }
            continue;
        }
        if character == '#' {
            in_comment = true;
            continue;
        }
        without_comments.push(character);
    }
    let mut collapsed = String::with_capacity(without_comments.len());
    let mut previous_space = false;
    for character in without_comments.chars() {
        if is_js_space(character) {
            if !previous_space {
                collapsed.push(' ');
            }
            previous_space = true;
        } else {
            collapsed.push(character);
            previous_space = false;
        }
    }
    Some(collapsed.trim_matches(is_js_space).to_string())
}

fn location_of(focus: &FocusNodePlan) -> Option<SourceLocation> {
    focus.source_location.clone()
}

/// The lint of one focus tree plan.
pub fn lint_focus_tree(plan: &FocusTreePlan, options: &FocusLintOptions) -> Result<Vec<Diagnostic>, ServiceError> {
    let mut diagnostics = collector();
    let mut work = FocusLintWorkBudget { used: 0 };
    if plan.focuses.len() > FOCUS_GRAPH_MAX_NODES {
        return Ok(vec![with_details(
            note("FOCUS_GRAPH_NODE_BUDGET_BLOCKED", Severity::Blocker, Category::Layout, "Focus graph exceeds the fixed traversal node ceiling".into(), None),
            json!({ "nodes": plan.focuses.len(), "maximumNodes": FOCUS_GRAPH_MAX_NODES }),
        )]);
    }
    let mut prerequisite_edge_count = 0usize;
    for focus in &plan.focuses {
        for group in &focus.prerequisites.groups {
            prerequisite_edge_count += group.focus_ids.len();
            if prerequisite_edge_count > FOCUS_GRAPH_MAX_EDGES {
                return Ok(vec![with_details(
                    note(
                        "FOCUS_GRAPH_EDGE_BUDGET_BLOCKED",
                        Severity::Blocker,
                        Category::Layout,
                        "Focus graph exceeds the fixed traversal edge ceiling".into(),
                        None,
                    ),
                    json!({ "edges": prerequisite_edge_count, "maximumEdges": FOCUS_GRAPH_MAX_EDGES }),
                )]);
            }
        }
    }
    let mut list: Vec<&FocusNodePlan> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut duplicate_order: Vec<&str> = Vec::new();
    let mut duplicates: HashMap<&str, Vec<&FocusNodePlan>> = HashMap::new();
    for focus in &plan.focuses {
        let group = duplicates.entry(focus.id.as_str()).or_default();
        if group.is_empty() {
            duplicate_order.push(focus.id.as_str());
        }
        group.push(focus);
        if !index.contains_key(focus.id.as_str()) {
            index.insert(focus.id.as_str(), list.len());
            list.push(focus);
        }
    }
    for id in &duplicate_order {
        let group = &duplicates[id];
        if group.len() < 2 {
            continue;
        }
        let mut diagnostic =
            note("FOCUS_DUPLICATE_ID", Severity::Error, Category::Reference, format!("Focus ID {id} is defined {} times", group.len()), location_of(group[0]));
        diagnostic.related = Some(group.iter().skip(1).filter_map(|f| f.source_location.clone()).collect());
        diagnostics.push(diagnostic);
    }
    let focuses: Focuses = (list.clone(), index.clone());
    let has_focus = |id: &str| index.contains_key(id);
    let index_has_focus = |id: &str| options.index.is_some_and(|i| i.has_symbol("focus", id));

    for focus in &list {
        if focus.prerequisites.operator != "and" {
            diagnostics.push(note(
                "FOCUS_PREREQUISITE_OUTER_MALFORMED",
                Severity::Error,
                Category::Syntax,
                format!("Focus {} prerequisite expression must use an outer AND", focus.id),
                location_of(focus),
            ));
        }
        for group in &focus.prerequisites.groups {
            let group_location = group.source_location.clone().or_else(|| location_of(focus));
            if group.operator != "or" || group.focus_ids.is_empty() {
                diagnostics.push(note(
                    "FOCUS_PREREQUISITE_GROUP_MALFORMED",
                    Severity::Error,
                    Category::Syntax,
                    format!("Focus {} contains an empty or non-OR prerequisite group", focus.id),
                    group_location.clone(),
                ));
            }
            if group.focus_ids.iter().collect::<HashSet<_>>().len() != group.focus_ids.len() {
                diagnostics.push(note(
                    "FOCUS_PREREQUISITE_GROUP_DUPLICATE",
                    Severity::Warning,
                    Category::Syntax,
                    format!("Focus {} repeats a target inside one OR group", focus.id),
                    group_location,
                ));
            }
        }
        for parent in prerequisite_ids(focus) {
            if has_focus(parent) || index_has_focus(parent) {
                continue;
            }
            diagnostics.push(with_details(
                note(
                    "FOCUS_PREREQUISITE_MISSING",
                    Severity::Error,
                    Category::Reference,
                    format!("Focus {} references missing prerequisite {parent}", focus.id),
                    location_of(focus),
                ),
                json!({ "focusId": focus.id, "target": parent }),
            ));
        }
    }

    let prerequisite_edges = |focus: &FocusNodePlan| prerequisite_ids(focus).into_iter().map(String::from).collect::<Vec<_>>();
    let prerequisite_cycles = graph_cycles(&focuses, &prerequisite_edges, &mut work)?;
    if prerequisite_cycles.depth_blocked {
        diagnostics.push(with_details(
            note(
                "FOCUS_GRAPH_DEPTH_BUDGET_BLOCKED",
                Severity::Blocker,
                Category::Layout,
                "Focus prerequisite graph exceeds the fixed traversal depth ceiling".into(),
                None,
            ),
            json!({ "graph": "prerequisite", "maximumDepth": FOCUS_GRAPH_MAX_DEPTH }),
        ));
    }
    if prerequisite_cycles.samples_truncated {
        diagnostics.push(with_details(
            note(
                "FOCUS_CYCLE_SAMPLES_TRUNCATED",
                Severity::Blocker,
                Category::Layout,
                "Focus prerequisite cycle samples exceed the fixed result ceiling".into(),
                None,
            ),
            json!({ "graph": "prerequisite", "maximumSamples": FOCUS_CYCLE_SAMPLE_MAX }),
        ));
    }
    for cycle in &prerequisite_cycles.cycles {
        let focus = cycle.first().and_then(|id| index.get(id.as_str())).map(|&i| list[i]);
        diagnostics.push(with_details(
            note(
                "FOCUS_PREREQUISITE_CYCLE",
                Severity::Error,
                Category::Reference,
                format!("Focus prerequisite cycle: {}", cycle.join(" -> ")),
                focus.and_then(location_of),
            ),
            json!({ "cycle": cycle }),
        ));
    }
    if prerequisite_cycles.depth_blocked {
        let mut values = diagnostics.values();
        sort_diagnostics(&mut values);
        return Ok(values);
    }

    let mut children: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for focus in &list {
        for parent in prerequisite_ids(focus) {
            children.entry(parent).or_default().insert(focus.id.as_str());
        }
    }
    let children_in_order = |id: &str| -> Vec<&str> {
        // The TypeScript set iterates in insertion order; the queue below only depends on the set.
        children.get(id).map(|set| set.iter().copied().collect()).unwrap_or_default()
    };
    for focus in &list {
        let parents = prerequisite_ids(focus).into_iter().filter(|id| has_focus(id)).count();
        let child_count = children.get(focus.id.as_str()).map_or(0, BTreeSet::len);
        if parents == 0 && child_count == 0 && list.len() > 1 {
            diagnostics.push(note(
                "FOCUS_ISOLATED",
                Severity::Warning,
                Category::Design,
                format!("Focus {} is isolated from the rest of the tree", focus.id),
                location_of(focus),
            ));
        }
    }

    if !plan.entry_focus_ids.is_empty() {
        let mut reachable: HashSet<&str> = HashSet::new();
        let mut queue: Vec<&str> = plan.entry_focus_ids.iter().map(String::as_str).filter(|id| has_focus(id)).collect();
        let mut cursor = 0;
        while cursor < queue.len() {
            let id = queue[cursor];
            cursor += 1;
            work.spend("entry reachability traversal", 1)?;
            if reachable.contains(id) {
                continue;
            }
            reachable.insert(id);
            for child in children_in_order(id) {
                queue.push(child);
            }
        }
        for focus in &list {
            if reachable.contains(focus.id.as_str()) {
                continue;
            }
            diagnostics.push(note(
                "FOCUS_UNREACHABLE",
                Severity::Warning,
                Category::Design,
                format!("Focus {} is unreachable from the declared entry focuses", focus.id),
                location_of(focus),
            ));
        }
    }

    let mut ancestor_memo: HashMap<String, HashSet<String>> = HashMap::new();
    for focus in &list {
        let ancestors = if focus.mutually_exclusive.is_empty() { HashSet::new() } else { ancestor_set(&focus.id, &focuses, &mut ancestor_memo, &mut work)? };
        for excluded in &focus.mutually_exclusive {
            if *excluded == focus.id || ancestors.contains(excluded) {
                diagnostics.push(with_details(
                    note(
                        "FOCUS_MUTUAL_EXCLUSION_CONTRADICTS_PATH",
                        Severity::Error,
                        Category::Reference,
                        if *excluded == focus.id {
                            format!("Focus {} excludes itself", focus.id)
                        } else {
                            format!("Focus {} excludes prerequisite ancestor {excluded}", focus.id)
                        },
                        location_of(focus),
                    ),
                    json!({ "focusId": focus.id, "excluded": excluded }),
                ));
            }
            if !has_focus(excluded) && !index_has_focus(excluded) {
                diagnostics.push(note(
                    "FOCUS_MUTUAL_EXCLUSION_MISSING",
                    Severity::Error,
                    Category::Reference,
                    format!("Focus {} excludes missing focus {excluded}", focus.id),
                    location_of(focus),
                ));
            }
        }
    }

    let relative_edges = |focus: &FocusNodePlan| match &focus.position {
        FocusPosition::Relative { relative_to, .. } => vec![relative_to.clone()],
        _ => Vec::new(),
    };
    for focus in &list {
        if let FocusPosition::Relative { relative_to, .. } = &focus.position {
            if !has_focus(relative_to) && !index_has_focus(relative_to) {
                diagnostics.push(note(
                    "FOCUS_RELATIVE_TARGET_MISSING",
                    Severity::Error,
                    Category::Layout,
                    format!("Focus {} has missing relative target {relative_to}", focus.id),
                    location_of(focus),
                ));
            }
        }
    }
    let relative_cycles = graph_cycles(&focuses, &relative_edges, &mut work)?;
    if relative_cycles.depth_blocked {
        diagnostics.push(with_details(
            note(
                "FOCUS_GRAPH_DEPTH_BUDGET_BLOCKED",
                Severity::Blocker,
                Category::Layout,
                "Focus relative-position graph exceeds the fixed traversal depth ceiling".into(),
                None,
            ),
            json!({ "graph": "relative-position", "maximumDepth": FOCUS_GRAPH_MAX_DEPTH }),
        ));
    }
    if relative_cycles.samples_truncated {
        diagnostics.push(with_details(
            note(
                "FOCUS_CYCLE_SAMPLES_TRUNCATED",
                Severity::Blocker,
                Category::Layout,
                "Focus relative-position cycle samples exceed the fixed result ceiling".into(),
                None,
            ),
            json!({ "graph": "relative-position", "maximumSamples": FOCUS_CYCLE_SAMPLE_MAX }),
        ));
    }
    for cycle in &relative_cycles.cycles {
        let focus = cycle.first().and_then(|id| index.get(id.as_str())).map(|&i| list[i]);
        diagnostics.push(with_details(
            note(
                "FOCUS_RELATIVE_POSITION_CYCLE",
                Severity::Error,
                Category::Layout,
                format!("Relative-position cycle: {}", cycle.join(" -> ")),
                focus.and_then(location_of),
            ),
            json!({ "cycle": cycle }),
        ));
    }
    if relative_cycles.depth_blocked {
        let mut values = diagnostics.values();
        sort_diagnostics(&mut values);
        return Ok(values);
    }

    let mut exclusion_pairs: HashSet<String> = HashSet::new();
    for focus in &list {
        for excluded in &focus.mutually_exclusive {
            work.spend("mutual-exclusion pair indexing", 1)?;
            let mut pair = [focus.id.as_str(), excluded.as_str()];
            pair.sort_by(|a, b| compare_code_units(a, b));
            exclusion_pairs.insert(pair.join("\0"));
        }
    }
    for focus in &list {
        for lock in &focus.route_locks {
            let excluded_set: HashSet<&String> = lock.excluded_focus_ids.iter().collect();
            let mut same: Vec<&String> = Vec::new();
            for id in &lock.required_focus_ids {
                work.spend("route-lock required/excluded comparison", 1)?;
                if excluded_set.contains(id) {
                    same.push(id);
                }
            }
            let mut incompatible = false;
            if lock.mode == "all" {
                let mut left_index = 0;
                while left_index < lock.required_focus_ids.len() && !incompatible {
                    let left = &lock.required_focus_ids[left_index];
                    for right_index in left_index + 1..lock.required_focus_ids.len() {
                        work.spend("route-lock incompatibility pair comparison", 1)?;
                        let right = &lock.required_focus_ids[right_index];
                        let pair = if compare_code_units(left, right) != std::cmp::Ordering::Greater {
                            format!("{left}\0{right}")
                        } else {
                            format!("{right}\0{left}")
                        };
                        if exclusion_pairs.contains(&pair) {
                            incompatible = true;
                            break;
                        }
                    }
                    left_index += 1;
                }
            }
            let lock_location = lock.source_location.clone().or_else(|| location_of(focus));
            if lock.always_impossible == Some(true) || !same.is_empty() || incompatible {
                diagnostics.push(with_details(
                    note(
                        "FOCUS_ROUTE_LOCK_IMPOSSIBLE",
                        Severity::Error,
                        Category::Design,
                        format!("Route lock {} on {} cannot be satisfied", lock.id, focus.id),
                        lock_location.clone(),
                    ),
                    json!({ "requiredAndExcluded": same, "incompatibleRequirements": incompatible }),
                ));
            }
            for targets in [&lock.required_focus_ids, &lock.excluded_focus_ids] {
                for target in targets {
                    work.spend("route-lock reference membership", 1)?;
                    if has_focus(target) || index_has_focus(target) {
                        continue;
                    }
                    diagnostics.push(note(
                        "FOCUS_ROUTE_LOCK_REFERENCE_MISSING",
                        Severity::Error,
                        Category::Reference,
                        format!("Route lock {} references missing focus {target}", lock.id),
                        lock_location.clone(),
                    ));
                }
            }
        }
        if focus.visibility != FocusVisibility::Normal && focus.reveal.is_none() && focus.allow_branch.is_none() {
            diagnostics.push(note(
                "FOCUS_HIDDEN_WITHOUT_REVEAL",
                Severity::Warning,
                Category::Design,
                format!("{} focus {} has no reveal path", visibility_name(focus.visibility), focus.id),
                location_of(focus),
            ));
        }
    }

    let computed_layout;
    let layout: &FocusLayoutResult = match options.layout {
        Some(layout) => layout,
        None => {
            computed_layout = layout_focus_tree(plan, &FocusLayoutOptions::default())?;
            &computed_layout
        }
    };
    diagnostics.push_many(layout.diagnostics.iter().cloned());
    let positions: HashMap<&str, &FocusLayoutNode> = layout.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut coordinate_owners: HashMap<(i64, i64), &str> = HashMap::new();
    for node in &layout.nodes {
        match coordinate_owners.get(&(node.x, node.y)) {
            Some(owner) if *owner != node.id => {
                let focus = index.get(node.id.as_str()).map(|&i| list[i]);
                diagnostics.push(note(
                    "FOCUS_DUPLICATE_COORDINATE",
                    Severity::Error,
                    Category::Layout,
                    format!("Focuses {owner} and {} share coordinate ({}, {})", node.id, node.x, node.y),
                    focus.and_then(location_of),
                ));
            }
            Some(_) => {}
            None => {
                coordinate_owners.insert((node.x, node.y), node.id.as_str());
            }
        }
    }

    let layout_pair_count = layout.nodes.len() as u64 * (layout.nodes.len() as u64).saturating_sub(1) / 2;
    if layout_pair_count > FOCUS_PAIR_COMPARISON_MAX {
        diagnostics.push(with_details(
            note(
                "FOCUS_LAYOUT_COMPARISON_BUDGET_BLOCKED",
                Severity::Blocker,
                Category::Layout,
                "Focus overlap analysis exceeds the fixed pair-comparison ceiling".into(),
                None,
            ),
            json!({ "comparisons": layout_pair_count, "maximumComparisons": FOCUS_PAIR_COMPARISON_MAX }),
        ));
    } else {
        for left_index in 0..layout.nodes.len() {
            let left = &layout.nodes[left_index];
            for right in &layout.nodes[left_index + 1..] {
                if !focus_nodes_visibly_overlap((left.x, left.y), (right.x, right.y)) {
                    continue;
                }
                let focus = index.get(right.id.as_str()).map(|&i| list[i]);
                diagnostics.push(with_details(
                    note(
                        "FOCUS_VISIBLE_OVERLAP",
                        Severity::Error,
                        Category::Layout,
                        format!("Focuses {} and {} visibly overlap", left.id, right.id),
                        focus.and_then(location_of),
                    ),
                    json!({ "focusIds": [left.id, right.id], "left": { "x": left.x, "y": left.y }, "right": { "x": right.x, "y": right.y } }),
                ));
            }
        }
    }

    struct Connector<'a> {
        parent_id: &'a str,
        child_id: &'a str,
        points: Vec<crate::geometry::FocusPoint>,
    }
    let mut connectors: Vec<Connector> = Vec::new();
    for focus in &list {
        for parent_id in prerequisite_ids(focus) {
            let (Some(parent), Some(child)) = (positions.get(parent_id), positions.get(focus.id.as_str())) else { continue };
            connectors.push(Connector {
                parent_id,
                child_id: focus.id.as_str(),
                points: flatten_focus_connector_curve(&focus_connector_curve((parent.x, parent.y), (child.x, child.y), &FocusGeometry::default())),
            });
        }
    }
    let connector_pair_count = connectors.len() as u64 * (connectors.len() as u64).saturating_sub(1) / 2;
    if connector_pair_count > FOCUS_PAIR_COMPARISON_MAX {
        diagnostics.push(with_details(
            note(
                "FOCUS_CONNECTOR_COMPARISON_BUDGET_BLOCKED",
                Severity::Blocker,
                Category::Layout,
                "Focus connector analysis exceeds the fixed pair-comparison ceiling".into(),
                None,
            ),
            json!({ "comparisons": connector_pair_count, "maximumComparisons": FOCUS_PAIR_COMPARISON_MAX }),
        ));
    } else {
        for first_index in 0..connectors.len() {
            let first = &connectors[first_index];
            for second in &connectors[first_index + 1..] {
                if first.parent_id == second.parent_id
                    || first.parent_id == second.child_id
                    || first.child_id == second.parent_id
                    || first.child_id == second.child_id
                {
                    continue;
                }
                if !focus_connector_polylines_intersect(&first.points, &second.points) {
                    continue;
                }
                let Some(&focus_index) = index.get(second.child_id) else { continue };
                diagnostics.push(with_details(
                    note(
                        "FOCUS_AVOIDABLE_CONNECTOR_CROSSING",
                        Severity::Warning,
                        Category::Layout,
                        format!("Connectors {} -> {} and {} -> {} cross", first.parent_id, first.child_id, second.parent_id, second.child_id),
                        location_of(list[focus_index]),
                    ),
                    json!({ "first": [first.parent_id, first.child_id], "second": [second.parent_id, second.child_id] }),
                ));
            }
        }
    }

    let language = options.localisation_language.unwrap_or("l_english");
    for focus in &list {
        let terminal = children.get(focus.id.as_str()).map_or(0, BTreeSet::len) == 0;
        let meaningful = focus.terminal_kind.is_some() || focus.payoff.is_some() || focus.completion_reward.is_some() || !focus.links.is_empty();
        if terminal && !meaningful {
            diagnostics.push(note(
                "FOCUS_TERMINAL_WITHOUT_PAYOFF",
                Severity::Warning,
                Category::Design,
                format!("Terminal focus {} has no payoff metadata, effect, or linked gameplay", focus.id),
                location_of(focus),
            ));
            if prerequisite_ids(focus).len() == 1 {
                diagnostics.push(note(
                    "FOCUS_WEAK_DANGLING_BRANCH",
                    Severity::Warning,
                    Category::Design,
                    format!("Focus {} ends a one-parent branch without a meaningful payoff", focus.id),
                    location_of(focus),
                ));
            }
        }
        if focus.icons.is_empty() {
            diagnostics.push(note("FOCUS_ICON_MISSING", Severity::Warning, Category::Design, format!("Focus {} has no icon", focus.id), location_of(focus)));
        }
        for icon in &focus.icons {
            let Some(workspace_index) = options.index else { continue };
            let (sprite, icon_location) = match icon {
                FocusIcon::Static { sprite, source_location } => (sprite, source_location),
                FocusIcon::Dynamic { sprite, source_location, .. } => (sprite, source_location),
            };
            if workspace_index.has_symbol("sprite", sprite) {
                continue;
            }
            let partial = workspace_index.has_skipped_source_for_kind("sprite");
            diagnostics.push(note(
                if partial { "FOCUS_ICON_REFERENCE_PARTIAL" } else { "FOCUS_ICON_REFERENCE_MISSING" },
                if partial { Severity::Warning } else { Severity::Error },
                Category::Reference,
                if partial {
                    format!("The partial shared inventory cannot verify sprite {sprite} for focus {}", focus.id)
                } else {
                    format!("Focus {} references missing sprite {sprite}", focus.id)
                },
                icon_location.clone().or_else(|| location_of(focus)),
            ));
        }
        if focus.localisation.title_key.is_empty() || focus.localisation.description_key.is_empty() {
            diagnostics.push(note(
                "FOCUS_LOCALISATION_KEY_MISSING",
                Severity::Warning,
                Category::Design,
                format!("Focus {} lacks title or description localisation metadata", focus.id),
                location_of(focus),
            ));
        } else if let Some(workspace_index) = options.index {
            for key in [&focus.localisation.title_key, &focus.localisation.description_key] {
                if workspace_index.has_symbol("localisation", &format!("{language}:{key}")) {
                    continue;
                }
                let partial = workspace_index.has_skipped_source_for_kind("localisation");
                diagnostics.push(with_details(
                    note(
                        if partial { "FOCUS_LOCALISATION_REFERENCE_PARTIAL" } else { "FOCUS_LOCALISATION_REFERENCE_MISSING" },
                        Severity::Warning,
                        Category::Reference,
                        if partial {
                            format!("The partial shared inventory cannot verify {language} localisation {key} for focus {}", focus.id)
                        } else {
                            format!("Focus {} has no {language} localisation for {key}", focus.id)
                        },
                        location_of(focus),
                    ),
                    json!({ "language": language, "key": key }),
                ));
            }
        }
        if focus.filters.is_empty() {
            diagnostics.push(note(
                "FOCUS_FILTER_MISSING",
                Severity::Warning,
                Category::Design,
                format!("Focus {} has no search filter metadata", focus.id),
                location_of(focus),
            ));
        }
        let branch = focus.branch_id.as_ref().and_then(|id| plan.branch_groups.iter().find(|b| &b.id == id));
        if (focus.ai.major_route || branch.is_some_and(|b| b.major)) && focus.ai.raw.is_none() && focus.ai.strategy_ids.is_empty() {
            diagnostics.push(note(
                "FOCUS_MAJOR_ROUTE_AI_MISSING",
                Severity::Warning,
                Category::Design,
                format!("Major-route focus {} has no AI weight or strategy metadata", focus.id),
                location_of(focus),
            ));
        }
        for link in &focus.links {
            let Some(available) = reference_set(options.references, &link.kind) else { continue };
            if available.contains(&link.target) {
                continue;
            }
            let partial = options.index.is_some_and(|i| i.has_skipped_source_for_kind(reference_symbol_kind(&link.kind)));
            diagnostics.push(with_details(
                note(
                    if partial { "FOCUS_GAMEPLAY_REFERENCE_PARTIAL" } else { "FOCUS_GAMEPLAY_REFERENCE_MISSING" },
                    if partial { Severity::Warning } else { Severity::Error },
                    Category::Reference,
                    if partial {
                        format!("The partial shared inventory cannot verify {} {} for focus {}", link.kind, link.target, focus.id)
                    } else {
                        format!("Focus {} references missing {} {}", focus.id, link.kind, link.target)
                    },
                    link.source_location.clone().or_else(|| location_of(focus)),
                ),
                json!({ "kind": link.kind, "target": link.target }),
            ));
        }
    }

    for branch in &plan.branch_groups {
        for focus_id in &branch.focus_ids {
            if has_focus(focus_id) {
                continue;
            }
            diagnostics.push(note(
                "FOCUS_BRANCH_MEMBER_MISSING",
                Severity::Error,
                Category::Reference,
                format!("Branch {} references missing focus {focus_id}", branch.id),
                plan.source_location.clone(),
            ));
        }
        if branch.major
            && branch.ai_strategy_ids.is_empty()
            && !branch.focus_ids.iter().any(|id| index.get(id.as_str()).is_some_and(|&i| list[i].ai.raw.is_some()))
        {
            diagnostics.push(note(
                "FOCUS_MAJOR_ROUTE_AI_MISSING",
                Severity::Warning,
                Category::Design,
                format!("Major branch {} has no route-specific AI metadata", branch.id),
                plan.source_location.clone(),
            ));
        }
    }

    if let Some(runtime) = &plan.runtime_assignment {
        if runtime.replaces_existing_country_tree && runtime.event_created_guard.is_none() {
            diagnostics.push(note(
                "FOCUS_RUNTIME_REPLACEMENT_UNSAFE",
                Severity::Error,
                Category::Design,
                format!("Tree {} replaces an existing country's runtime tree without an event-created guard", plan.id),
                plan.source_location.clone(),
            ));
        }
    }

    let mut reward_order: Vec<String> = Vec::new();
    let mut rewards: HashMap<String, Vec<&FocusNodePlan>> = HashMap::new();
    for focus in &list {
        let Some(reward) = normalized_reward(focus) else { continue };
        if reward == "{}" {
            continue;
        }
        let group = rewards.entry(reward.clone()).or_default();
        if group.is_empty() {
            reward_order.push(reward);
        }
        group.push(focus);
    }
    for reward in &reward_order {
        let group = &rewards[reward];
        if group.len() < options.generic_reward_threshold.unwrap_or(3) {
            continue;
        }
        for focus in group {
            let ids: Vec<&String> = group.iter().map(|f| &f.id).collect();
            diagnostics.push(with_details(
                note(
                    "FOCUS_REPEATED_GENERIC_REWARD",
                    Severity::Warning,
                    Category::Design,
                    format!("Focus {} repeats the same reward pattern across {} focuses", focus.id, group.len()),
                    location_of(focus),
                ),
                json!({ "focusIds": ids }),
            ));
        }
    }

    let mut values = diagnostics.values();
    sort_diagnostics(&mut values);
    let _ = Map::<String, Value>::new();
    Ok(values)
}
