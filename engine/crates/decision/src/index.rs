//! The part of the shared symbol index the decision analyzer reads.
//!
//! Adapted from `src/hoi4_agent_tools/core/index.ts` (`walkBlock`, `finalize`) through the engine
//! port in `crates/engine/src/symbol_index/` and the `findAll`/`find` calls of
//! `decision/source-inventory.ts` and `decision/cost.ts`, commit `a21e67d8`.
//!
//! The TypeScript analyzer received the scan's `SymbolIndex` and asked it for `findAll` of
//! `decision_category` and `decision` and for `find` of `scripted_effect`. The engine receives the
//! scanned files only, so this module rebuilds exactly those answers from them, with the rules of
//! the engine's index (`crates/engine/src/symbol_index/walk.rs` `Walker::walk` and
//! `SymbolIndex::finalize`, themselves ports of `core/index.ts` `walkBlock` and `finalize`):
//!
//! - a definition is recorded for a block of a `.txt`, `.gui` or `.gfx` file (not a map table);
//! - under `common/decisions/` a block at depth 0 is a category and a block at depth 1 of a file
//!   outside `categories/` is a decision of that category, unless it is one of the category's own
//!   fields;
//! - under `common/scripted_effects/` a block at depth 0 is a scripted effect;
//! - the focus, palette and shared-focus rules of the walk come first and take the block;
//! - a file the parser cut off at a ceiling is skipped, as the index skips it (the scan's
//!   `complete` flag, which the caller passes, already says so);
//! - a symbol of a shadowed file is overridden, and so is every definition of a decision that is
//!   not the one of the highest load order whose file is not shadowed. Categories add up, so only
//!   a shadowed file overrides one.

use std::collections::{HashMap, HashSet};

use hoi4_conditions::corpus::Corpus;
use hoi4_core::canonical::compare_code_units;
use hoi4_engine::symbol_index::reader::{Assignment, Block, Value};
use serde_json::Value as Json;

/// `DECISION_CATEGORY_FIELDS` of the index walk.
const CATEGORY_FIELDS: &[&str] =
    &["allowed", "available", "icon", "picture", "priority", "scripted_gui", "target_root_trigger", "visible", "visible_when_empty"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Decision,
    DecisionCategory,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Decision => "decision",
            Kind::DecisionCategory => "decision_category",
        }
    }
}

/// One definition: the TypeScript `SymbolRecord` as far as the analyzer reads it.
#[derive(Clone, Debug)]
pub(crate) struct Symbol {
    pub kind: Kind,
    pub id: String,
    /// The category of a decision (`metadata.category`).
    pub category: Option<String>,
    /// Index into the corpus's files.
    pub file: usize,
    pub location: Json,
    pub overridden: bool,
    pub source_shadowed: bool,
}

pub(crate) struct DecisionIndex {
    /// In indexing order: by load order and display path of the file, then in file order.
    pub symbols: Vec<Symbol>,
    /// Ids a `find('scripted_effect', id)` answers: defined in a file that is not shadowed.
    pub scripted_effects: HashSet<String>,
}

fn lower_path(relative: &str) -> String {
    relative.replace('\\', "/").to_lowercase()
}

/// The walk's earlier arms that take a block before the decision rules see it: a focus tree, a
/// continuous focus palette, a shared or joint focus at depth 0, and a focus of a tree or of a
/// palette.
fn taken_by_focus_rules(key: &str, has_id: bool, parent: Option<&str>, depth: usize) -> bool {
    if !has_id {
        return false;
    }
    key == "focus_tree"
        || key == "continuous_focus_palette"
        || (key == "focus" && parent == Some("continuous_focus_palette"))
        || ((key == "shared_focus" || key == "joint_focus") && depth == 0)
        || (key == "focus" && parent == Some("focus_tree"))
}

fn eligible_script(relative_path: &str) -> bool {
    let lower = relative_path.to_lowercase();
    if lower.ends_with(".yml") || lower.ends_with("adjacencies.csv") || lower.ends_with("supply_nodes.txt") || lower.ends_with("railways.txt") {
        return false;
    }
    lower.ends_with(".txt") || lower.ends_with(".gui") || lower.ends_with(".gfx")
}

fn block_of<'b, 'a>(assignment: &'b Assignment<'a>) -> Option<&'b Block<'a>> {
    match &assignment.value {
        Value::Block(block) => Some(block),
        Value::Scalar(_) => None,
    }
}

/// `sourceOrder` of the TypeScript inventory: id, then load order (highest first), then path.
pub(crate) fn source_order(left: (&str, u32, &str), right: (&str, u32, &str)) -> std::cmp::Ordering {
    compare_code_units(left.0, right.0).then_with(|| right.1.cmp(&left.1)).then_with(|| compare_code_units(left.2, right.2))
}

/// Builds the index of the decision-related definitions. `Err` names the file the corpus could
/// not read or found changed since the scan.
pub(crate) fn build(corpus: &Corpus<'_>) -> Result<DecisionIndex, String> {
    let files = corpus.files();
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|&a, &b| files[a].load_order.cmp(&files[b].load_order).then_with(|| compare_code_units(&files[a].display_path, &files[b].display_path)));
    let mut symbols: Vec<Symbol> = Vec::new();
    let mut scripted_effects: HashSet<String> = HashSet::new();
    let wanted: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| {
            let file = &files[i];
            let path = lower_path(&file.relative_path);
            eligible_script(&file.relative_path) && (path.starts_with("common/decisions/") || path.starts_with("common/scripted_effects/"))
        })
        .collect();
    corpus.prefetch(&wanted);
    for &i in &order {
        let file = &files[i];
        if !eligible_script(&file.relative_path) {
            continue;
        }
        let path = lower_path(&file.relative_path);
        let decisions = path.starts_with("common/decisions/");
        let effects = path.starts_with("common/scripted_effects/");
        if !decisions && !effects {
            continue;
        }
        if let Err(message) = corpus.text(i) {
            return Err(message);
        }
        let Some(document) = corpus.document(i) else {
            return Err(format!("{} cannot be read", file.display_path));
        };
        if document.document.diagnostics.is_partial() {
            continue;
        }
        let shadowed = file.shadowed_by.is_some();
        for assignment in document.document.root.assignments() {
            let Some(child) = block_of(assignment) else { continue };
            let key: &str = &assignment.key.value;
            let has_id = child.first_scalar("id").is_some();
            // A block a focus rule takes is no definition here, but the walk still descends into it.
            let taken = taken_by_focus_rules(key, has_id, None, 0);
            if effects {
                if !taken && !shadowed {
                    scripted_effects.insert(key.to_string());
                }
                continue;
            }
            let location =
                |id: &str, assignment: &Assignment<'_>| document.positions.node_location(&file.display_path, assignment.key.start, assignment.end(), Some(id));
            if !taken {
                symbols.push(Symbol {
                    kind: Kind::DecisionCategory,
                    id: key.to_string(),
                    category: None,
                    file: i,
                    location: location(key, assignment),
                    overridden: shadowed,
                    source_shadowed: shadowed,
                });
            }
            if path.starts_with("common/decisions/categories/") {
                continue;
            }
            for member in child.assignments() {
                let Some(inner) = block_of(member) else { continue };
                let member_key: &str = &member.key.value;
                if taken_by_focus_rules(member_key, inner.first_scalar("id").is_some(), Some(key), 1) || CATEGORY_FIELDS.contains(&member_key) {
                    continue;
                }
                symbols.push(Symbol {
                    kind: Kind::Decision,
                    id: member_key.to_string(),
                    category: Some(key.to_string()),
                    file: i,
                    location: location(member_key, member),
                    overridden: shadowed,
                    source_shadowed: shadowed,
                });
            }
        }
    }
    finalize(files, &mut symbols);
    Ok(DecisionIndex { symbols, scripted_effects })
}

/// `finalize`: the active definition of a decision is the one of the highest load order (then the
/// first display path) whose file is not shadowed; every other one is overridden. A category is
/// overridden only by its file being shadowed.
fn finalize(files: &[hoi4_core::files::ScannedFile], symbols: &mut [Symbol]) {
    let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, symbol) in symbols.iter().enumerate() {
        if symbol.kind == Kind::Decision {
            groups.entry(symbol.id.as_str()).or_default().push(i);
        }
    }
    let mut overridden: Vec<(usize, bool)> = Vec::new();
    for group in groups.values_mut() {
        group.sort_by(|&a, &b| {
            let (left, right) = (&files[symbols[a].file], &files[symbols[b].file]);
            right.load_order.cmp(&left.load_order).then_with(|| compare_code_units(&left.display_path, &right.display_path))
        });
        let active = group.iter().copied().find(|&i| !symbols[i].source_shadowed);
        for &i in group.iter() {
            overridden.push((i, if let Some(active) = active { i != active } else { symbols[i].overridden }));
        }
    }
    for (i, value) in overridden {
        symbols[i].overridden = value;
    }
}

#[cfg(test)]
mod tests {
    use hoi4_conditions::corpus::TextStore;

    use super::*;
    use crate::testing::file;

    fn index_of(files: Vec<hoi4_core::files::ScannedFile>) -> Vec<(Kind, String, bool)> {
        let store = TextStore::new(files);
        let corpus = Corpus::new(&store);
        build(&corpus).unwrap().symbols.into_iter().map(|s| (s.kind, s.id, s.overridden)).collect()
    }

    #[test]
    fn a_category_holds_its_decisions_but_not_its_own_fields() {
        let found = index_of(vec![file("common/decisions/a.txt", "cat = { icon = x allowed = { } visible = { } d1 = { } d2 = { } scalar = 5 }")]);
        assert_eq!(found, [(Kind::DecisionCategory, "cat".into(), false), (Kind::Decision, "d1".into(), false), (Kind::Decision, "d2".into(), false)]);
    }

    #[test]
    fn category_files_define_categories_only() {
        let found = index_of(vec![file("common/decisions/categories/a.txt", "cat = { icon = x d1 = { } }")]);
        assert_eq!(found, [(Kind::DecisionCategory, "cat".into(), false)]);
    }

    #[test]
    fn other_directories_define_nothing() {
        assert!(index_of(vec![file("common/ideas/a.txt", "cat = { d1 = { } }")]).is_empty());
    }

    #[test]
    fn a_focus_rule_takes_the_block_before_the_decision_rules() {
        let found =
            index_of(vec![file("common/decisions/a.txt", "cat = { focus = { id = x } real = { } }\nshared_focus = { id = y }\nfocus_tree = { id = z }")]);
        assert_eq!(found, [(Kind::DecisionCategory, "cat".into(), false), (Kind::Decision, "focus".into(), false), (Kind::Decision, "real".into(), false)]);
        // Inside a focus tree, a block named `focus` with an id is a focus and takes no decision.
        let found = index_of(vec![file("common/decisions/a.txt", "focus_tree = { id = t focus = { id = x } inner = { } }")]);
        assert_eq!(found, [(Kind::Decision, "inner".into(), false)]);
    }

    #[test]
    fn the_highest_load_order_wins_and_the_rest_are_overridden() {
        let mut vanilla = file("common/decisions/v.txt", "cat = { shared = { } }");
        vanilla.load_order = 0;
        let found = index_of(vec![vanilla, file("common/decisions/m.txt", "cat = { shared = { } }")]);
        assert_eq!(
            found,
            [
                (Kind::DecisionCategory, "cat".into(), false),
                (Kind::Decision, "shared".into(), true),
                (Kind::DecisionCategory, "cat".into(), false),
                (Kind::Decision, "shared".into(), false),
            ]
        );
    }

    #[test]
    fn a_shadowed_file_overrides_every_definition_it_holds() {
        let mut shadowed = file("common/decisions/v.txt", "cat = { only_here = { } }");
        shadowed.shadowed_by = Some("mod:common/decisions/v.txt".into());
        let found = index_of(vec![shadowed]);
        assert_eq!(found, [(Kind::DecisionCategory, "cat".into(), true), (Kind::Decision, "only_here".into(), true)]);
    }

    #[test]
    fn scripted_effects_of_shadowed_files_are_not_found() {
        let store = TextStore::new(vec![file("common/scripted_effects/a.txt", "live = { }"), {
            let mut f = file("common/scripted_effects/b.txt", "gone = { }");
            f.shadowed_by = Some("x".into());
            f
        }]);
        let index = build(&Corpus::new(&store)).unwrap();
        assert!(index.scripted_effects.contains("live"));
        assert!(!index.scripted_effects.contains("gone"));
    }
}
