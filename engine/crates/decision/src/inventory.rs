//! The decision source inventory: active decisions and categories joined to their source blocks.
//!
//! Ported from `src/hoi4_agent_tools/decision/source-inventory.ts` (`decisionFieldNames`,
//! `decisionTargetCatalog`, `decisionSourceInventory` and their helpers), commit `a21e67d8`. The
//! TypeScript inventory read the scan's shared symbol index; here [`crate::index`] rebuilds the
//! part of it the analyzer needs from the scanned files. The sources borrow their syntax trees
//! from the request's [`Corpus`], so they live as long as the borrow of the corpus.

use std::ops::Deref;

use hoi4_conditions::corpus::Corpus;
use hoi4_conditions::model::SourceDocument;
use hoi4_core::files::RootKind;
use hoi4_engine::symbol_index::reader::{Assignment, Block, Value};
use serde::Serialize;
use serde_json::Value as Json;

use crate::index::{DecisionIndex, Kind, Symbol, source_order};

/// `decisionFieldNames`, in the TypeScript order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Allowed,
    Visible,
    Available,
    Targets,
    TargetArray,
    StateTrigger,
    TargetRootTrigger,
    TargetTrigger,
    Cost,
    CustomCostTrigger,
    CustomCostText,
    CompleteEffect,
    FireOnlyOnce,
    DaysReEnable,
    DaysRemove,
    RemoveTrigger,
    RemoveEffect,
    CancelTrigger,
    CancelIfNotVisible,
    CancelEffect,
    DaysMissionTimeout,
    TimeoutEffect,
    Activation,
    SelectableMission,
    AiWillDo,
}

impl Field {
    pub const ALL: [Field; 25] = [
        Field::Allowed,
        Field::Visible,
        Field::Available,
        Field::Targets,
        Field::TargetArray,
        Field::StateTrigger,
        Field::TargetRootTrigger,
        Field::TargetTrigger,
        Field::Cost,
        Field::CustomCostTrigger,
        Field::CustomCostText,
        Field::CompleteEffect,
        Field::FireOnlyOnce,
        Field::DaysReEnable,
        Field::DaysRemove,
        Field::RemoveTrigger,
        Field::RemoveEffect,
        Field::CancelTrigger,
        Field::CancelIfNotVisible,
        Field::CancelEffect,
        Field::DaysMissionTimeout,
        Field::TimeoutEffect,
        Field::Activation,
        Field::SelectableMission,
        Field::AiWillDo,
    ];

    /// The field's key in the source.
    pub fn name(self) -> &'static str {
        match self {
            Field::Allowed => "allowed",
            Field::Visible => "visible",
            Field::Available => "available",
            Field::Targets => "targets",
            Field::TargetArray => "target_array",
            Field::StateTrigger => "state_trigger",
            Field::TargetRootTrigger => "target_root_trigger",
            Field::TargetTrigger => "target_trigger",
            Field::Cost => "cost",
            Field::CustomCostTrigger => "custom_cost_trigger",
            Field::CustomCostText => "custom_cost_text",
            Field::CompleteEffect => "complete_effect",
            Field::FireOnlyOnce => "fire_only_once",
            Field::DaysReEnable => "days_re_enable",
            Field::DaysRemove => "days_remove",
            Field::RemoveTrigger => "remove_trigger",
            Field::RemoveEffect => "remove_effect",
            Field::CancelTrigger => "cancel_trigger",
            Field::CancelIfNotVisible => "cancel_if_not_visible",
            Field::CancelEffect => "cancel_effect",
            Field::DaysMissionTimeout => "days_mission_timeout",
            Field::TimeoutEffect => "timeout_effect",
            Field::Activation => "activation",
            Field::SelectableMission => "selectable_mission",
            Field::AiWillDo => "ai_will_do",
        }
    }
}

/// `DecisionFields`: every occurrence of each known field, in source order.
pub struct Fields<'a> {
    items: Vec<Vec<&'a Assignment<'a>>>,
}

impl<'a> Fields<'a> {
    fn of(block: &'a Block<'a>) -> Fields<'a> {
        Fields { items: Field::ALL.iter().map(|field| block.assignments().filter(|assignment| assignment.key.value == field.name()).collect()).collect() }
    }

    pub fn get(&self, field: Field) -> &[&'a Assignment<'a>] {
        let position = Field::ALL.iter().position(|candidate| *candidate == field).unwrap_or(0);
        &self.items[position]
    }

    /// The fields that occur, with their number of occurrences, in field order.
    pub fn counts(&self) -> Vec<(&'static str, usize)> {
        Field::ALL.iter().zip(&self.items).filter(|(_, items)| !items.is_empty()).map(|(field, items)| (field.name(), items.len())).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionKind {
    Decision,
    Mission,
}

/// What a decision and a category source have in common (`DecisionSource` and
/// `DecisionCategorySource` of the TypeScript).
pub struct SourceBase<'a> {
    pub id: String,
    /// The display path of the file.
    pub path: String,
    pub root_kind: RootKind,
    pub load_order: u32,
    pub source_hash: String,
    pub location: Option<Json>,
    pub document: &'a SourceDocument<'a>,
    pub block: &'a Block<'a>,
    pub fields: Fields<'a>,
}

pub struct DecisionSource<'a> {
    pub base: SourceBase<'a>,
    pub category: String,
    pub kind: DecisionKind,
}

pub struct CategorySource<'a> {
    pub base: SourceBase<'a>,
}

impl<'a> Deref for DecisionSource<'a> {
    type Target = SourceBase<'a>;
    fn deref(&self) -> &SourceBase<'a> {
        &self.base
    }
}

impl<'a> Deref for CategorySource<'a> {
    type Target = SourceBase<'a>;
    fn deref(&self) -> &SourceBase<'a> {
        &self.base
    }
}

/// `DecisionTargetCatalog`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetCatalog {
    pub targeted: bool,
    pub explicit_targets: Vec<String>,
    pub target_arrays: Vec<String>,
    pub state_filters: Vec<String>,
    pub has_target_root_trigger: bool,
    pub has_target_trigger: bool,
}

/// The value of an assignment when it is a scalar.
pub(crate) fn scalar<'b>(assignment: Option<&'b Assignment<'_>>) -> Option<&'b str> {
    match &assignment?.value {
        Value::Scalar(scalar) => Some(scalar.value.as_ref()),
        Value::Block(_) => None,
    }
}

pub(crate) fn block_value<'b, 'a>(assignment: Option<&'b Assignment<'a>>) -> Option<&'b Block<'a>> {
    match &assignment?.value {
        Value::Block(block) => Some(block),
        Value::Scalar(_) => None,
    }
}

/// The bare scalars of a block, in order (`entries.filter(type === 'scalar')`).
pub(crate) fn bare_scalars(block: &Block<'_>) -> Vec<String> {
    block.scalars().map(|scalar| scalar.value.to_string()).collect()
}

/// Static targeting declarations; scenario evaluation determines whether a target qualifies.
pub fn decision_target_catalog(source: &DecisionSource<'_>) -> TargetCatalog {
    let mut explicit_targets: Vec<String> = Vec::new();
    for assignment in source.fields.get(Field::Targets) {
        let Value::Block(block) = &assignment.value else { continue };
        explicit_targets.extend(bare_scalars(block));
        for state in block.assignments().filter(|entry| entry.key.value == "state") {
            if let Value::Scalar(value) = &state.value {
                explicit_targets.push(value.value.to_string());
            }
        }
    }
    let target_arrays: Vec<String> = source.fields.get(Field::TargetArray).iter().filter_map(|assignment| scalar(Some(assignment)).map(String::from)).collect();
    let state_filters: Vec<String> =
        source.fields.get(Field::StateTrigger).iter().filter_map(|assignment| scalar(Some(assignment)).map(String::from)).collect();
    let has_target_root_trigger = !source.fields.get(Field::TargetRootTrigger).is_empty();
    let has_target_trigger = !source.fields.get(Field::TargetTrigger).is_empty();
    TargetCatalog {
        targeted: !explicit_targets.is_empty()
            || !target_arrays.is_empty()
            || state_filters.iter().any(|filter| filter != "no")
            || has_target_root_trigger
            || has_target_trigger,
        explicit_targets,
        target_arrays,
        state_filters,
        has_target_root_trigger,
        has_target_trigger,
    }
}

/// An overridden definition, as the TypeScript inventory lists it
/// (`Pick<SymbolRecord, 'kind' | 'id' | 'path' | 'rootKind' | 'loadOrder' | 'location' | 'sourceShadowed'>`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverrideRecord {
    pub kind: &'static str,
    pub id: String,
    pub path: String,
    pub root_kind: RootKind,
    pub load_order: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<Json>,
    pub source_shadowed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UnresolvedDefinition {
    pub kind: &'static str,
    pub id: String,
    pub path: String,
    pub reason: String,
}

/// `DecisionSourceInventory`.
pub struct Inventory<'a> {
    pub source_revision: String,
    pub complete: bool,
    pub skipped_source_count: u64,
    pub decisions: Vec<DecisionSource<'a>>,
    pub categories: Vec<CategorySource<'a>>,
    pub overrides: Vec<OverrideRecord>,
    pub unresolved_definitions: Vec<UnresolvedDefinition>,
}

/// What the TypeScript `ScanSnapshot` contributes besides its files and index.
pub struct SnapshotFacts<'s> {
    pub revision: &'s str,
    pub complete: bool,
    pub skipped_source_count: u64,
}

fn category_block<'a>(document: &'a SourceDocument<'a>, id: &str) -> Option<&'a Block<'a>> {
    document.document.root.assignments().filter(|assignment| assignment.key.value == id).find_map(|assignment| match &assignment.value {
        Value::Block(block) => Some(block),
        Value::Scalar(_) => None,
    })
}

/// A file may open the same category block more than once; the decision is in one of them.
fn decision_block<'a>(document: &'a SourceDocument<'a>, category: &str, id: &str) -> Option<&'a Block<'a>> {
    document
        .document
        .root
        .assignments()
        .filter(|assignment| assignment.key.value == category)
        .flat_map(|assignment| match &assignment.value {
            Value::Block(block) => Some(block),
            Value::Scalar(_) => None,
        })
        .flat_map(|block| block.assignments().filter(|member| member.key.value == id))
        .find_map(|member| match &member.value {
            Value::Block(block) => Some(block),
            Value::Scalar(_) => None,
        })
}

fn sorted_active<'i>(index: &'i DecisionIndex, kind: Kind, corpus: &Corpus<'_>) -> Vec<&'i Symbol> {
    let files = corpus.files();
    let mut symbols: Vec<&Symbol> = index.symbols.iter().filter(|symbol| symbol.kind == kind && !symbol.overridden).collect();
    symbols.sort_by(|a, b| {
        let (left, right) = (&files[a.file], &files[b.file]);
        source_order((&a.id, left.load_order, &left.display_path), (&b.id, right.load_order, &right.display_path))
    });
    symbols
}

/// `decisionSourceInventory`: reuses the index's active and overridden selection.
pub(crate) fn decision_source_inventory<'a, 't: 'a>(facts: &SnapshotFacts<'_>, corpus: &'a Corpus<'t>, index: &DecisionIndex) -> Inventory<'a> {
    let files = corpus.files();
    let mut unresolved_definitions = Vec::new();
    let mut categories = Vec::new();
    let mut decisions = Vec::new();
    let mut overrides: Vec<&Symbol> = index.symbols.iter().filter(|symbol| symbol.overridden).collect();
    // `[...categories, ...decisions].filter(overridden).sort(sourceOrder)`: the sort is stable.
    let mut by_kind: Vec<&Symbol> = overrides.iter().copied().filter(|symbol| symbol.kind == Kind::DecisionCategory).collect();
    by_kind.extend(overrides.iter().copied().filter(|symbol| symbol.kind == Kind::Decision));
    overrides = by_kind;
    overrides.sort_by(|a, b| {
        let (left, right) = (&files[a.file], &files[b.file]);
        source_order((&a.id, left.load_order, &left.display_path), (&b.id, right.load_order, &right.display_path))
    });
    let overrides = overrides
        .into_iter()
        .map(|symbol| {
            let file = &files[symbol.file];
            OverrideRecord {
                kind: symbol.kind.name(),
                id: symbol.id.clone(),
                path: file.display_path.clone(),
                root_kind: file.root_kind,
                load_order: file.load_order,
                location: Some(symbol.location.clone()),
                source_shadowed: symbol.source_shadowed,
            }
        })
        .collect();

    for symbol in sorted_active(index, Kind::DecisionCategory, corpus) {
        let file = &files[symbol.file];
        let document: Option<&'a SourceDocument<'a>> = corpus.document(symbol.file);
        let block = document.and_then(|document| category_block(document, &symbol.id));
        let (Some(document), Some(block)) = (document, block) else {
            unresolved_definitions.push(UnresolvedDefinition {
                kind: "decision_category",
                id: symbol.id.clone(),
                path: file.display_path.clone(),
                reason: "Active category index entry could not be matched to a source block".into(),
            });
            continue;
        };
        categories.push(CategorySource {
            base: SourceBase {
                id: symbol.id.clone(),
                path: file.display_path.clone(),
                root_kind: file.root_kind,
                load_order: file.load_order,
                source_hash: file.sha256.clone(),
                location: Some(symbol.location.clone()),
                document,
                block,
                fields: Fields::of(block),
            },
        });
    }

    for symbol in sorted_active(index, Kind::Decision, corpus) {
        let file = &files[symbol.file];
        let category = symbol.category.clone();
        let document: Option<&'a SourceDocument<'a>> = corpus.document(symbol.file);
        let block = match (&document, &category) {
            (Some(document), Some(category)) => decision_block(document, category, &symbol.id),
            _ => None,
        };
        let (Some(document), Some(category), Some(block)) = (document, category, block) else {
            unresolved_definitions.push(UnresolvedDefinition {
                kind: "decision",
                id: symbol.id.clone(),
                path: file.display_path.clone(),
                reason: "Active decision index entry could not be matched to a source block".into(),
            });
            continue;
        };
        let fields = Fields::of(block);
        let kind = if fields.get(Field::DaysMissionTimeout).is_empty() { DecisionKind::Decision } else { DecisionKind::Mission };
        decisions.push(DecisionSource {
            base: SourceBase {
                id: symbol.id.clone(),
                path: file.display_path.clone(),
                root_kind: file.root_kind,
                load_order: file.load_order,
                source_hash: file.sha256.clone(),
                location: Some(symbol.location.clone()),
                document,
                block,
                fields,
            },
            category,
            kind,
        });
    }

    Inventory {
        source_revision: facts.revision.to_string(),
        complete: facts.complete && unresolved_definitions.is_empty(),
        skipped_source_count: facts.skipped_source_count,
        decisions,
        categories,
        overrides,
        unresolved_definitions,
    }
}
