//! Weighted-surface discovery over Clausewitz source: which weighted blocks a request can mean.
//!
//! Ported from `src/hoi4_agent_tools/probability/source-analysis.ts` (`inventoryWeightedSurfaces`,
//! `discoverWeightedSurface`, `expandCandidatePool`, the per-surface candidate walkers,
//! `sourceContexts`, `candidatesAtSourceLine`) and from the pure helpers of
//! `src/hoi4_agent_tools/probability/service.ts` (`resolveSourceBackedAdapter`,
//! `missingScenarioInputs`, `blockingInspectionUnresolved`), commit `a21e67d8`.
//!
//! Differences from the TypeScript, none visible in the output except where noted:
//! - the TypeScript read a scan snapshot (files with bytes); here the request's files come through
//!   a [`Corpus`] and the scan revision is passed as `source_revision`. The corpus reads the
//!   snapshot's `files` only (`shadowed_by`, `relative_path`, `sha256`, `display_path`);
//! - inline Clausewitz and virtual patches are not files of the corpus. The caller builds an
//!   [`InlineSource`] from the request's source and passes its [`SourceDocument`] as `inline`;
//! - DEVIATION: the inline file's `loadOrder` is `u32::MAX` (the TypeScript used
//!   `Number.MAX_SAFE_INTEGER`, which `Provenance.load_order: u32` cannot hold);
//! - a selected file that cannot be read or changed since the scan is refused with
//!   `PROBABILITY_SOURCE_UNREADABLE` (the TypeScript scan always held the bytes);
//! - the `walkAssignments` list is a pre-order visitor over a shared ancestor stack, in the same
//!   order and with the same ancestors, so a large file is not copied once per assignment;
//! - `blockingInspectionUnresolved` takes the parts of the evaluation it reads, because the
//!   exact-candidate evaluation type lives in `evaluation.rs`.

use std::collections::HashSet;
use std::fmt;

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use hoi4_engine::symbol_index::reader::{Assignment, Block, EncodingLoss, Value as Src, decode, parse_clausewitz_detailed, windows_1252_loss};
use indexmap::IndexSet;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::adapters::probability_adapter;
use crate::condition::{ast_path_for, node_location};
use crate::corpus::Corpus;
use crate::model::{AdapterId, Map, ParentRandomPool, Provenance, SourceDocument, TriState, Unresolved, WeightedCandidate, WeightedSurface};
use crate::pos::Positions;

/// `ServiceError` of `core/result.ts`: a stable upper-case code, a message and optional details.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceError {
    pub code: String,
    pub message: String,
    pub details: Option<Map<Value>>,
}

impl ServiceError {
    pub fn new(code: &str, message: impl Into<String>, details: Option<Map<Value>>) -> ServiceError {
        ServiceError { code: code.to_string(), message: message.into(), details }
    }

    /// The error as `{ code, message, details? }`.
    pub fn to_json(&self) -> Value {
        let mut out = serde_json::Map::new();
        out.insert("code".into(), Value::from(self.code.clone()));
        out.insert("message".into(), Value::from(self.message.clone()));
        if let Some(details) = &self.details {
            out.insert("details".into(), Value::Object(details.iter().map(|(key, value)| (key.clone(), value.clone())).collect()));
        }
        Value::Object(out)
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ServiceError {}

fn details(pairs: Vec<(&str, Value)>) -> Option<Map<Value>> {
    Some(pairs.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
}

/// `ProbabilitySourceInput`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_clausewitz: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_source_hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateCatalogEntry {
    pub id: String,
    pub provenance: Vec<Provenance>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightedSurfaceInventoryEntry {
    pub adapter_id: AdapterId,
    pub candidate_count: usize,
    pub identifier_match_count: usize,
    pub candidate_pool_match_count: usize,
    pub example_candidate_ids: Vec<String>,
    pub candidate_catalog: Vec<CandidateCatalogEntry>,
    pub source_paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightedSurfaceInventory {
    pub source_revision: String,
    pub source_hash: String,
    pub files_scanned: Vec<String>,
    pub adapters: Vec<WeightedSurfaceInventoryEntry>,
}

pub const SOURCE_BACKED_ADAPTER_IDS: [AdapterId; 10] = [
    AdapterId::EventMeanTimeToHappen,
    AdapterId::EventOptionAiChance,
    AdapterId::DecisionAiWillDo,
    AdapterId::MissionAiWillDo,
    AdapterId::NationalFocusAiWillDo,
    AdapterId::TechnologyAiWillDo,
    AdapterId::DoctrineAiWillDo,
    AdapterId::DirectRandom,
    AdapterId::RandomList,
    AdapterId::AiStrategyFactor,
];

const EVENT_KEYS: [&str; 5] = ["country_event", "news_event", "state_event", "unit_leader_event", "operative_leader_event"];

const INLINE_DISPLAY_PATH: &str = "proposed:inline-probability-source.txt";
const INLINE_RELATIVE_PATH: &str = "proposed/inline-probability-source.txt";
/// DEVIATION: the TypeScript `Number.MAX_SAFE_INTEGER`, which `Provenance.load_order` cannot hold.
const INLINE_LOAD_ORDER: u64 = 9_007_199_254_740_991;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `normalized`: lower-case path with forward slashes and no leading `./`.
fn normalized(value: &str) -> String {
    let slashed = value.replace('\\', "/");
    slashed.strip_prefix("./").unwrap_or(&slashed).to_lowercase()
}

// ----------------------------------------------------------------------------------------------
// Inline source
// ----------------------------------------------------------------------------------------------

/// The text of an inline probability source (`inlineClausewitz` or `virtualPatch`), the stand-in
/// file the TypeScript built for it. The caller owns it and lends its parsed document to the
/// functions of this module.
pub struct InlineSource {
    decoded: String,
    byte_len: usize,
    loss: Option<EncodingLoss>,
    sha256: String,
}

impl InlineSource {
    /// The inline source of a request: `virtualPatch` first, then `inlineClausewitz`.
    pub fn from_input(source: &SourceInput) -> Option<InlineSource> {
        let text = source.virtual_patch.as_deref().or(source.inline_clausewitz.as_deref())?;
        Some(InlineSource::new(text))
    }

    pub fn new(text: &str) -> InlineSource {
        let bytes = text.as_bytes();
        let (decoded, lossy) = decode(bytes);
        let loss = if lossy { windows_1252_loss(bytes) } else { None };
        InlineSource { decoded: decoded.into_owned(), byte_len: bytes.len(), loss, sha256: hash_canonical(&json!({ "text": text })) }
    }

    /// The parsed document, a `fixture`-rooted file named `proposed:inline-probability-source.txt`.
    pub fn document(&self) -> SourceDocument<'_> {
        SourceDocument {
            path: INLINE_DISPLAY_PATH,
            root_kind: "fixture".to_string(),
            load_order: INLINE_LOAD_ORDER,
            sha256: &self.sha256,
            positions: Positions::new(&self.decoded),
            document: parse_clausewitz_detailed(&self.decoded, self.byte_len, self.loss.as_ref()),
            ast_index: Default::default(),
        }
    }
}

// ----------------------------------------------------------------------------------------------
// AST walking and candidate construction
// ----------------------------------------------------------------------------------------------

/// `SourceContext`: a parsed file with the relative path the analyzers see.
struct SourceContext<'a> {
    doc: &'a SourceDocument<'a>,
    relative_path: String,
    inline: bool,
}

#[derive(Clone, Copy)]
struct Ancestor<'a> {
    key: &'a str,
    assignment: &'a Assignment<'a>,
}

type Visitor<'v, 'a> = dyn FnMut(&'a Assignment<'a>, &[Ancestor<'a>]) + 'v;

/// `walkAssignments`: every assignment in pre-order with the assignments it is nested in.
fn walk<'a>(block: &'a Block<'a>, ancestors: &mut Vec<Ancestor<'a>>, visit: &mut Visitor<'_, 'a>) {
    for assignment in block.assignments() {
        visit(assignment, ancestors);
        if let Src::Block(inner) = &assignment.value {
            ancestors.push(Ancestor { key: &assignment.key.value, assignment });
            walk(inner, ancestors, visit);
            ancestors.pop();
        }
    }
}

fn walk_all<'a>(ctx: &SourceContext<'a>, visit: &mut Visitor<'_, 'a>) {
    walk(&ctx.doc.document.root, &mut Vec::new(), visit);
}

fn block_of<'a>(assignment: &'a Assignment<'a>) -> Option<&'a Block<'a>> {
    match &assignment.value {
        Src::Block(block) => Some(block),
        Src::Scalar(_) => None,
    }
}

/// `childBlocks(block, key)[0]`.
fn first_child<'a>(block: &'a Block<'a>, key: &'static str) -> Option<&'a Block<'a>> {
    block.child_blocks(key).next()
}

#[derive(Clone, Copy)]
enum Node<'a> {
    Assignment(&'a Assignment<'a>),
    Block(&'a Block<'a>),
}

impl Node<'_> {
    fn span(self) -> (u32, u32) {
        match self {
            Node::Assignment(assignment) => (assignment.key.start, assignment.end()),
            Node::Block(block) => (block.start, block.end),
        }
    }
}

fn provenance(ctx: &SourceContext<'_>, node: Node<'_>, symbol: Option<&str>) -> Provenance {
    let (start, end) = node.span();
    let doc = ctx.doc;
    Provenance {
        path: doc.path.to_string(),
        root_kind: doc.root_kind.clone(),
        load_order: doc.load_order,
        source_hash: doc.sha256.to_string(),
        location: Some(node_location(doc, start, end, symbol)),
        ast_path: ast_path_for(doc, start, end),
        symbol: symbol.map(str::to_string),
        helper_chain: None,
    }
}

#[derive(Default)]
struct Options<'a> {
    weight_block: Option<&'a Block<'a>>,
    eligibility_block: Option<&'a Block<'a>>,
    value_expression: Option<String>,
    metadata: Map<Value>,
    parent_random_pools: Option<Vec<ParentRandomPool<'a>>>,
}

fn weight_candidate<'a>(
    adapter_id: AdapterId,
    id: String,
    source_kind: &str,
    default_value: &str,
    ctx: &SourceContext<'a>,
    definition: Node<'a>,
    options: Options<'a>,
) -> WeightedCandidate<'a> {
    let provenance = vec![provenance(ctx, definition, Some(&id))];
    WeightedCandidate {
        id,
        adapter_id,
        source_kind: source_kind.to_string(),
        default_value: default_value.to_string(),
        value_expression: options.value_expression,
        weight_block: options.weight_block,
        eligibility_block: options.eligibility_block,
        document: Some(ctx.doc),
        provenance,
        metadata: options.metadata,
        parent_random_pools: options.parent_random_pools,
    }
}

fn meta(pairs: Vec<(&str, Value)>) -> Map<Value> {
    pairs.into_iter().map(|(key, value)| (key.to_string(), value)).collect()
}

/// A deep copy of a candidate (the AST and document references are shared).
pub fn clone_candidate<'a>(candidate: &WeightedCandidate<'a>) -> WeightedCandidate<'a> {
    WeightedCandidate {
        id: candidate.id.clone(),
        adapter_id: candidate.adapter_id,
        source_kind: candidate.source_kind.clone(),
        default_value: candidate.default_value.clone(),
        value_expression: candidate.value_expression.clone(),
        weight_block: candidate.weight_block,
        eligibility_block: candidate.eligibility_block,
        document: candidate.document,
        provenance: candidate.provenance.clone(),
        metadata: candidate.metadata.clone(),
        parent_random_pools: candidate.parent_random_pools.as_ref().map(|pools| pools.iter().map(clone_pool).collect()),
    }
}

pub fn clone_pool<'a>(pool: &ParentRandomPool<'a>) -> ParentRandomPool<'a> {
    ParentRandomPool { id: pool.id.clone(), selected_entry_index: pool.selected_entry_index, candidates: pool.candidates.iter().map(clone_candidate).collect() }
}

fn event_candidates<'a>(ctx: &SourceContext<'a>, adapter_id: AdapterId) -> Vec<WeightedCandidate<'a>> {
    let mut output = Vec::new();
    walk_all(ctx, &mut |assignment, ancestors| {
        let Some(event) = block_of(assignment) else { return };
        if !ancestors.is_empty() || !EVENT_KEYS.contains(&&*assignment.key.value) {
            return;
        }
        let Some(event_id) = event.first_scalar("id").map(|scalar| scalar.value.to_string()) else { return };
        if adapter_id == AdapterId::EventMeanTimeToHappen {
            let Some(mtth) = first_child(event, "mean_time_to_happen") else { return };
            output.push(weight_candidate(
                adapter_id,
                event_id.clone(),
                &assignment.key.value,
                "0",
                ctx,
                Node::Assignment(assignment),
                Options {
                    weight_block: Some(mtth),
                    eligibility_block: first_child(event, "trigger"),
                    metadata: meta(vec![("eventId", Value::from(event_id))]),
                    ..Options::default()
                },
            ));
            return;
        }
        for (index, option) in event.child_blocks("option").enumerate() {
            let chance = first_child(option, "ai_chance");
            let name = option.first_scalar("name").map(|scalar| scalar.value.to_string()).unwrap_or_else(|| format!("{event_id}.option.{}", index + 1));
            output.push(weight_candidate(
                adapter_id,
                name,
                "event_option",
                "1",
                ctx,
                Node::Block(option),
                Options {
                    weight_block: chance,
                    eligibility_block: first_child(option, "trigger"),
                    metadata: meta(vec![("eventId", Value::from(event_id.clone())), ("optionIndex", Value::from(index))]),
                    ..Options::default()
                },
            ));
        }
    });
    output
}

fn focus_candidates<'a>(ctx: &SourceContext<'a>) -> Vec<WeightedCandidate<'a>> {
    let mut output = Vec::new();
    walk_all(ctx, &mut |assignment, ancestors| {
        let Some(focus) = block_of(assignment) else { return };
        if &*assignment.key.value != "focus" || ancestors.last().map(|ancestor| ancestor.key) != Some("focus_tree") {
            return;
        }
        let Some(id) = focus.first_scalar("id").map(|scalar| scalar.value.to_string()) else { return };
        output.push(weight_candidate(
            AdapterId::NationalFocusAiWillDo,
            id,
            "focus",
            "1",
            ctx,
            Node::Assignment(assignment),
            Options {
                weight_block: first_child(focus, "ai_will_do"),
                eligibility_block: first_child(focus, "available"),
                metadata: meta(vec![
                    ("prerequisiteBlocks", Value::from(focus.child_blocks("prerequisite").count())),
                    ("hasBypass", Value::from(focus.child_blocks("bypass").next().is_some())),
                ]),
                ..Options::default()
            },
        ));
    });
    output
}

const DECISION_IGNORED: [&str; 9] =
    ["allowed", "available", "icon", "picture", "priority", "scripted_gui", "target_root_trigger", "visible", "visible_when_empty"];

fn decision_candidates<'a>(ctx: &SourceContext<'a>, adapter_id: AdapterId) -> Vec<WeightedCandidate<'a>> {
    let source_path = normalized(&ctx.relative_path);
    if !ctx.inline && !source_path.starts_with("common/decisions/") {
        return Vec::new();
    }
    let mut output = Vec::new();
    walk_all(ctx, &mut |assignment, ancestors| {
        let Some(body) = block_of(assignment) else { return };
        if ancestors.len() != 1 {
            return;
        }
        let category = ancestors[0].key;
        if category == "focus_tree"
            || category == "continuous_focus_palette"
            || category == "technologies"
            || EVENT_KEYS.contains(&category)
            || DECISION_IGNORED.contains(&&*assignment.key.value)
        {
            return;
        }
        // days_remove is not a mission marker: ordinary decisions often carry days_remove = -1.
        let mission = body.first_scalar("is_mission").is_some_and(|scalar| scalar.value == "yes") || body.first_scalar("days_mission_timeout").is_some();
        if (adapter_id == AdapterId::MissionAiWillDo) != mission {
            return;
        }
        let Some(weight) = first_child(body, "ai_will_do") else { return };
        output.push(weight_candidate(
            adapter_id,
            assignment.key.value.to_string(),
            if mission { "mission" } else { "decision" },
            "1",
            ctx,
            Node::Assignment(assignment),
            Options {
                weight_block: Some(weight),
                eligibility_block: first_child(body, "available"),
                metadata: meta(vec![("category", Value::from(category))]),
                ..Options::default()
            },
        ));
    });
    output
}

fn technology_candidates<'a>(ctx: &SourceContext<'a>, adapter_id: AdapterId) -> Vec<WeightedCandidate<'a>> {
    let mut output = Vec::new();
    let source_path = normalized(&ctx.relative_path);
    walk_all(ctx, &mut |assignment, ancestors| {
        let Some(body) = block_of(assignment) else { return };
        let key: &str = &assignment.key.value;
        let classic = adapter_id == AdapterId::TechnologyAiWillDo
            && source_path.starts_with("common/technologies/")
            && ancestors.len() == 1
            && ancestors[0].key == "technologies"
            && !key.starts_with('@');
        let doctrine =
            adapter_id == AdapterId::DoctrineAiWillDo && source_path.starts_with("common/doctrines/") && ancestors.is_empty() && !key.starts_with('@');
        if !classic && !doctrine {
            return;
        }
        let Some(weight) = first_child(body, "ai_will_do") else { return };
        output.push(weight_candidate(
            adapter_id,
            key.to_string(),
            if doctrine { "doctrine" } else { "technology" },
            "1",
            ctx,
            Node::Assignment(assignment),
            Options {
                weight_block: Some(weight),
                eligibility_block: first_child(body, "allow").or_else(|| first_child(body, "available")),
                metadata: meta(vec![("sourcePath", Value::from(source_path.clone()))]),
                ..Options::default()
            },
        ));
    });
    output
}

/// The `start` and `end` line of a location value.
fn lines_of(location: &Value) -> (u64, u64) {
    let line = |which: &str| location.get(which).and_then(|position| position.get("line")).and_then(Value::as_u64).unwrap_or(0);
    (line("start"), line("end"))
}

fn random_list_entry_candidates<'a>(ctx: &SourceContext<'a>, list: &'a Assignment<'a>) -> Vec<WeightedCandidate<'a>> {
    let Some(body) = block_of(list) else { return Vec::new() };
    let location = node_location(ctx.doc, list.key.start, list.end(), None);
    let (start_line, end_line) = lines_of(&location);
    let block_id = format!("{}:{start_line}", ctx.relative_path);
    let mut output = Vec::new();
    for (index, entry) in body.assignments().enumerate() {
        let Some(entry_body) = block_of(entry) else { continue };
        let trigger = first_child(entry_body, "trigger").or_else(|| first_child(entry_body, "limit"));
        output.push(weight_candidate(
            AdapterId::RandomList,
            format!("{block_id}.entry.{}", index + 1),
            "random_list_entry",
            &entry.key.value,
            ctx,
            Node::Assignment(entry),
            Options {
                weight_block: Some(entry_body),
                eligibility_block: trigger,
                metadata: meta(vec![
                    ("randomListId", Value::from(block_id.clone())),
                    ("entryIndex", Value::from(index)),
                    ("poolStartLine", Value::from(start_line)),
                    ("poolEndLine", Value::from(end_line)),
                ]),
                ..Options::default()
            },
        ));
    }
    output
}

fn parent_random_pools<'a>(ctx: &SourceContext<'a>, ancestors: &[Ancestor<'a>]) -> Vec<ParentRandomPool<'a>> {
    let mut output = Vec::new();
    for index in 0..ancestors.len().saturating_sub(1) {
        let list = ancestors[index].assignment;
        let selected_entry = ancestors[index + 1].assignment;
        let Some(list_body) = block_of(list) else { continue };
        if &*list.key.value != "random_list" {
            continue;
        }
        let Some(selected_entry_index) =
            list_body.assignments().filter(|entry| matches!(entry.value, Src::Block(_))).position(|entry| std::ptr::eq(entry, selected_entry))
        else {
            continue;
        };
        let candidates = random_list_entry_candidates(ctx, list);
        let id = match candidates.first().and_then(|candidate| candidate.metadata.get("randomListId")) {
            Some(Value::String(id)) => id.clone(),
            _ => format!("random-list-{index}"),
        };
        output.push(ParentRandomPool { id, selected_entry_index, candidates });
    }
    output
}

fn random_candidates<'a>(ctx: &SourceContext<'a>, adapter_id: AdapterId) -> Vec<WeightedCandidate<'a>> {
    let wanted = if adapter_id == AdapterId::DirectRandom { "random" } else { "random_list" };
    let mut output = Vec::new();
    walk_all(ctx, &mut |assignment, ancestors| {
        if &*assignment.key.value != wanted {
            return;
        }
        let Some(body) = block_of(assignment) else { return };
        if adapter_id == AdapterId::DirectRandom {
            let location = node_location(ctx.doc, assignment.key.start, assignment.end(), None);
            let block_id = format!("{}:{}", ctx.relative_path, lines_of(&location).0);
            let Some(chance) = body.first_scalar("chance") else { return };
            output.push(weight_candidate(
                adapter_id,
                block_id.clone(),
                "random",
                "0",
                ctx,
                Node::Assignment(assignment),
                Options {
                    value_expression: Some(chance.value.to_string()),
                    metadata: meta(vec![("randomBlockId", Value::from(block_id))]),
                    ..Options::default()
                },
            ));
            return;
        }
        let parents = parent_random_pools(ctx, ancestors);
        for mut candidate in random_list_entry_candidates(ctx, assignment) {
            if !parents.is_empty() {
                candidate.parent_random_pools = Some(parents.iter().map(clone_pool).collect());
            }
            output.push(candidate);
        }
    });
    output
}

fn ai_strategy_candidates<'a>(ctx: &SourceContext<'a>) -> Vec<WeightedCandidate<'a>> {
    let mut output = Vec::new();
    walk_all(ctx, &mut |assignment, _| {
        let Some(body) = block_of(assignment) else { return };
        let Some(kind) = body.first_scalar("type").map(|scalar| scalar.value.to_string()) else { return };
        if kind != "research_weight_factor" && kind != "research_tech" && kind != "focus" {
            return;
        }
        let Some(value) = body.first_scalar("value") else { return };
        let target = body.first_scalar("id").map(|scalar| scalar.value.to_string()).unwrap_or_else(|| "unspecified".to_string());
        let location = node_location(ctx.doc, assignment.key.start, assignment.end(), None);
        let id = format!("{kind}:{target}:{}:{}", ctx.relative_path, lines_of(&location).0);
        output.push(weight_candidate(
            AdapterId::AiStrategyFactor,
            id,
            "ai_strategy",
            "0",
            ctx,
            Node::Assignment(assignment),
            Options {
                value_expression: Some(value.value.to_string()),
                metadata: meta(vec![("strategyType", Value::from(kind)), ("target", Value::from(target))]),
                ..Options::default()
            },
        ));
    });
    output
}

fn candidates_for<'a>(ctx: &SourceContext<'a>, adapter_id: AdapterId) -> Vec<WeightedCandidate<'a>> {
    match adapter_id {
        AdapterId::EventMeanTimeToHappen | AdapterId::EventOptionAiChance => event_candidates(ctx, adapter_id),
        AdapterId::DecisionAiWillDo | AdapterId::MissionAiWillDo => decision_candidates(ctx, adapter_id),
        AdapterId::NationalFocusAiWillDo => focus_candidates(ctx),
        AdapterId::TechnologyAiWillDo | AdapterId::DoctrineAiWillDo => technology_candidates(ctx, adapter_id),
        AdapterId::DirectRandom | AdapterId::RandomList => random_candidates(ctx, adapter_id),
        AdapterId::AiStrategyFactor => ai_strategy_candidates(ctx),
        AdapterId::CustomWeightedPool => Vec::new(),
    }
}

// ----------------------------------------------------------------------------------------------
// Source scoping
// ----------------------------------------------------------------------------------------------

fn unreadable(corpus: &Corpus<'_>, index: usize) -> ServiceError {
    let reason = match corpus.text(index) {
        Err(message) => message,
        Ok(_) => "the file could not be parsed".to_string(),
    };
    ServiceError::new(
        "PROBABILITY_SOURCE_UNREADABLE",
        format!("Probability source cannot be read: {reason}"),
        details(vec![("path", Value::from(corpus.files()[index].display_path.clone()))]),
    )
}

fn corpus_context<'a, 't: 'a>(corpus: &'a Corpus<'t>, index: usize, relative_path: String) -> Result<SourceContext<'a>, ServiceError> {
    let doc = corpus.document(index).ok_or_else(|| unreadable(corpus, index))?;
    Ok(SourceContext { doc, relative_path, inline: false })
}

/// `sourceContexts`: the files a request's source selects, parsed.
fn source_contexts<'a, 't: 'a>(
    corpus: &'a Corpus<'t>,
    source: &SourceInput,
    inline: Option<&'a SourceDocument<'a>>,
) -> Result<Vec<SourceContext<'a>>, ServiceError> {
    let files = corpus.files();
    if let Some(snapshot_path) = &source.snapshot_path {
        let (Some(path), Some(expected)) = (&source.path, &source.expected_source_hash) else {
            return Err(ServiceError::new("PROBABILITY_SNAPSHOT_CONTRACT_REQUIRED", "Frozen source requires a logical path and exact snapshot hash", None));
        };
        if source.inline_clausewitz.is_some() || source.virtual_patch.is_some() {
            return Err(ServiceError::new("PROBABILITY_SNAPSHOT_CONTRACT_REQUIRED", "Frozen source requires a logical path and exact snapshot hash", None));
        }
        let wanted = normalized(snapshot_path);
        let selected: Vec<usize> =
            (0..files.len()).filter(|&index| files[index].shadowed_by.is_none() && normalized(&files[index].relative_path) == wanted).collect();
        if selected.len() != 1 {
            return Err(ServiceError::new(
                "PROBABILITY_SNAPSHOT_NOT_FOUND",
                "Frozen source must resolve to one active authorized file",
                details(vec![("snapshotPath", Value::from(snapshot_path.clone()))]),
            ));
        }
        let index = selected[0];
        if &files[index].sha256 != expected {
            return Err(ServiceError::new(
                "PROBABILITY_SOURCE_STALE",
                "Frozen probability source hash is stale",
                details(vec![("expectedSourceHash", Value::from(expected.clone())), ("actualSourceHashes", json!([files[index].sha256]))]),
            ));
        }
        return Ok(vec![corpus_context(corpus, index, normalized(path))?]);
    }
    if source.inline_clausewitz.is_some() || source.virtual_patch.is_some() {
        let doc =
            inline.ok_or_else(|| ServiceError::new("PROBABILITY_INLINE_SOURCE_MISSING", "The inline probability source was not parsed by the caller", None))?;
        return Ok(vec![SourceContext { doc, relative_path: INLINE_RELATIVE_PATH.to_string(), inline: true }]);
    }
    let requested = source.path.as_deref().map(normalized);
    let selected: Vec<usize> = (0..files.len())
        .filter(|&index| {
            let file = &files[index];
            if file.shadowed_by.is_some() || !file.relative_path.to_lowercase().ends_with(".txt") {
                return false;
            }
            match &requested {
                None => true,
                Some(requested) => {
                    let relative = normalized(&file.relative_path);
                    relative == *requested || relative.ends_with(&format!("/{requested}"))
                }
            }
        })
        .collect();
    if requested.is_some() && selected.is_empty() {
        return Err(ServiceError::new("PROBABILITY_SOURCE_NOT_FOUND", "Probability source path was not found", details(vec![("path", json!(source.path))])));
    }
    if let Some(expected) = &source.expected_source_hash
        && selected.iter().any(|&index| &files[index].sha256 != expected)
    {
        return Err(ServiceError::new(
            "PROBABILITY_SOURCE_STALE",
            "Probability source hash is stale",
            details(vec![
                ("expectedSourceHash", Value::from(expected.clone())),
                ("actualSourceHashes", Value::from(selected.iter().map(|&index| Value::from(files[index].sha256.clone())).collect::<Vec<_>>())),
            ]),
        ));
    }
    corpus.prefetch(&selected);
    selected.into_iter().map(|index| corpus_context(corpus, index, files[index].relative_path.clone())).collect()
}

fn identifier_matches(candidate: &WeightedCandidate<'_>, identifier: &str) -> bool {
    candidate.id == identifier || candidate.metadata.values().any(|value| value.as_str() == Some(identifier))
}

fn same_pool(candidate: &WeightedCandidate<'_>, selected: &WeightedCandidate<'_>) -> bool {
    match candidate.adapter_id {
        AdapterId::EventOptionAiChance => candidate.metadata.get("eventId") == selected.metadata.get("eventId"),
        AdapterId::RandomList => candidate.metadata.get("randomListId") == selected.metadata.get("randomListId"),
        _ => candidate.id == selected.id,
    }
}

/// A pool entry that names no candidate but names a categorical pool, such as an event ID for
/// its options or a random_list ID, stands for every candidate of that pool.
pub fn expand_candidate_pool(candidates: &[WeightedCandidate<'_>], candidate_pool: &[String]) -> Vec<String> {
    if candidate_pool.is_empty() {
        return Vec::new();
    }
    let ids: HashSet<&str> = candidates.iter().map(|candidate| candidate.id.as_str()).collect();
    let mut expanded: IndexSet<String> = IndexSet::new();
    for entry in candidate_pool {
        if ids.contains(entry.as_str()) {
            expanded.insert(entry.clone());
            continue;
        }
        let members: Vec<&WeightedCandidate<'_>> = candidates
            .iter()
            .filter(|candidate| {
                candidate.metadata.get("eventId").and_then(Value::as_str) == Some(entry)
                    || candidate.metadata.get("randomListId").and_then(Value::as_str) == Some(entry)
            })
            .collect();
        if members.is_empty() {
            expanded.insert(entry.clone());
        }
        for member in members {
            expanded.insert(member.id.clone());
        }
    }
    expanded.into_iter().collect()
}

/// JavaScript `String(value)` of a metadata value that may be absent.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "null".to_string(),
        Some(other) => other.to_string(),
    }
}

fn number_of(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

fn candidates_at_source_line<'a>(candidates: Vec<WeightedCandidate<'a>>, adapter_id: AdapterId, line: Option<u32>) -> Vec<WeightedCandidate<'a>> {
    let Some(line) = line else { return candidates };
    let line = f64::from(line);
    let mut selected: Vec<WeightedCandidate<'a>> = candidates
        .into_iter()
        .filter(|candidate| {
            let in_definition = candidate.provenance.first().and_then(|first| first.location.as_ref()).is_some_and(|location| {
                let (start, end) = lines_of(location);
                line >= start as f64 && line <= end as f64
            });
            let in_pool = match (number_of(candidate.metadata.get("poolStartLine")), number_of(candidate.metadata.get("poolEndLine"))) {
                (Some(start), Some(end)) => (start..=end).contains(&line),
                _ => false,
            };
            in_definition || in_pool
        })
        .collect();
    if adapter_id != AdapterId::EventOptionAiChance && adapter_id != AdapterId::RandomList {
        return selected;
    }
    let pool_property = if adapter_id == AdapterId::EventOptionAiChance { "eventId" } else { "randomListId" };
    let mut pools: Vec<(Option<Value>, f64)> = Vec::new();
    for candidate in &selected {
        let span = match (number_of(candidate.metadata.get("poolStartLine")), number_of(candidate.metadata.get("poolEndLine"))) {
            (Some(start), Some(end)) => end - start,
            _ => MAX_SAFE_INTEGER,
        };
        let key = candidate.metadata.get(pool_property);
        match pools.iter_mut().find(|(existing, _)| existing.as_ref() == key) {
            Some(existing) => {
                if span < existing.1 {
                    existing.1 = span;
                }
            }
            None => pools.push((key.cloned(), span)),
        }
    }
    // JavaScript `sort` is stable, as is this one.
    pools.sort_by(|(left_key, left), (right_key, right)| {
        let by_span = (left - right).partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal);
        by_span.then_with(|| compare_code_units(&js_string(left_key.as_ref()), &js_string(right_key.as_ref())))
    });
    if let Some((selected_pool, _)) = pools.first() {
        selected.retain(|candidate| candidate.metadata.get(pool_property) == selected_pool.as_ref());
    }
    selected
}

fn sort_by_id(candidates: &mut [WeightedCandidate<'_>]) {
    candidates.sort_by(|left, right| compare_code_units(&left.id, &right.id));
}

fn source_hash_of(contexts: &[SourceContext<'_>]) -> String {
    let mut hashes = serde_json::Map::new();
    for context in contexts {
        hashes.insert(context.doc.path.to_string(), Value::from(context.doc.sha256));
    }
    hash_canonical(&Value::Object(hashes))
}

// ----------------------------------------------------------------------------------------------
// Entry points
// ----------------------------------------------------------------------------------------------

/// `inventoryWeightedSurfaces`: how many weighted blocks each adapter finds in the source.
pub fn inventory_weighted_surfaces<'a, 't: 'a>(
    corpus: &'a Corpus<'t>,
    source_revision: &str,
    source: &SourceInput,
    inline: Option<&'a SourceDocument<'a>>,
    candidate_pool: &[String],
    adapter_ids: Option<&[AdapterId]>,
) -> Result<WeightedSurfaceInventory, ServiceError> {
    let contexts = source_contexts(corpus, source, inline)?;
    let adapter_ids = adapter_ids.unwrap_or(&SOURCE_BACKED_ADAPTER_IDS);
    let mut adapters: Vec<WeightedSurfaceInventoryEntry> = adapter_ids
        .iter()
        .copied()
        .filter(|adapter_id| *adapter_id != AdapterId::CustomWeightedPool)
        .map(|adapter_id| {
            let mut candidates: Vec<WeightedCandidate<'a>> = contexts.iter().flat_map(|context| candidates_for(context, adapter_id)).collect();
            candidates = candidates_at_source_line(candidates, adapter_id, source.line);
            sort_by_id(&mut candidates);
            let wanted: HashSet<String> = expand_candidate_pool(&candidates, candidate_pool).into_iter().collect();
            let mut example_ids: IndexSet<&str> = IndexSet::new();
            for candidate in &candidates {
                example_ids.insert(&candidate.id);
            }
            let mut paths: IndexSet<&str> = IndexSet::new();
            for candidate in &candidates {
                for provenance in &candidate.provenance {
                    paths.insert(&provenance.path);
                }
            }
            let mut source_paths: Vec<String> = paths.into_iter().map(str::to_string).collect();
            source_paths.sort_by(|left, right| compare_code_units(left, right));
            WeightedSurfaceInventoryEntry {
                adapter_id,
                candidate_count: candidates.len(),
                identifier_match_count: match &source.identifier {
                    None => candidates.len(),
                    Some(identifier) => candidates.iter().filter(|candidate| identifier_matches(candidate, identifier)).count(),
                },
                candidate_pool_match_count: if candidate_pool.is_empty() {
                    candidates.len()
                } else {
                    candidates.iter().filter(|candidate| wanted.contains(&candidate.id)).count()
                },
                example_candidate_ids: example_ids.into_iter().take(10).map(str::to_string).collect(),
                candidate_catalog: candidates
                    .iter()
                    .map(|candidate| CandidateCatalogEntry { id: candidate.id.clone(), provenance: candidate.provenance.clone() })
                    .collect(),
                source_paths,
            }
        })
        .collect();
    adapters.sort_by(|left, right| compare_code_units(left.adapter_id.as_str(), right.adapter_id.as_str()));
    Ok(WeightedSurfaceInventory {
        source_revision: source_revision.to_string(),
        source_hash: source_hash_of(&contexts),
        files_scanned: contexts.iter().map(|context| context.doc.path.to_string()).collect(),
        adapters,
    })
}

/// `discoverWeightedSurface`: the candidates of one adapter in the requested source.
pub fn discover_weighted_surface<'a, 't: 'a>(
    corpus: &'a Corpus<'t>,
    source_revision: &str,
    adapter_id: AdapterId,
    source: &SourceInput,
    inline: Option<&'a SourceDocument<'a>>,
    candidate_pool: &[String],
) -> Result<WeightedSurface<'a>, ServiceError> {
    let contexts = source_contexts(corpus, source, inline)?;
    let mut candidates: Vec<WeightedCandidate<'a>> = contexts.iter().flat_map(|context| candidates_for(context, adapter_id)).collect();
    sort_by_id(&mut candidates);
    candidates = candidates_at_source_line(candidates, adapter_id, source.line);
    let candidate_pool = expand_candidate_pool(&candidates, candidate_pool);
    let local_categorical_pool = adapter_id == AdapterId::EventOptionAiChance || adapter_id == AdapterId::RandomList;
    let mut complete_local_pool_ids: Option<HashSet<String>> = None;
    if let Some(identifier) = &source.identifier {
        let Some(selected_index) = candidates.iter().position(|candidate| identifier_matches(candidate, identifier)) else {
            return Err(ServiceError::new(
                "PROBABILITY_IDENTIFIER_NOT_FOUND",
                "No weighted source matched the requested identifier",
                details(vec![("identifier", Value::from(identifier.clone())), ("adapterId", Value::from(adapter_id.as_str()))]),
            ));
        };
        if local_categorical_pool {
            let selected = &candidates[selected_index];
            let keep: Vec<bool> = candidates.iter().map(|candidate| same_pool(candidate, selected)).collect();
            let mut flags = keep.into_iter();
            candidates.retain(|_| flags.next().unwrap_or(false));
            complete_local_pool_ids = Some(candidates.iter().map(|candidate| candidate.id.clone()).collect());
        } else if candidate_pool.is_empty() {
            let selected = candidates.swap_remove(selected_index);
            candidates = vec![selected];
        }
    }
    let candidates_before_explicit_pool_ids: Vec<(String, String)> =
        if local_categorical_pool { candidates.iter().map(|candidate| (candidate.id.clone(), pool_key(adapter_id, candidate))).collect() } else { Vec::new() };
    if !candidate_pool.is_empty() {
        let wanted: HashSet<&str> = candidate_pool.iter().map(String::as_str).collect();
        candidates.retain(|candidate| wanted.contains(candidate.id.as_str()));
    }
    if candidates.is_empty() && adapter_id != AdapterId::CustomWeightedPool {
        return Err(ServiceError::new(
            "PROBABILITY_SURFACE_EMPTY",
            "No weighted blocks matched this request",
            details(vec![("adapterId", Value::from(adapter_id.as_str())), ("source", json!(source))]),
        ));
    }
    let missing_candidates: Vec<&String> = candidate_pool.iter().filter(|id| !candidates.iter().any(|candidate| &candidate.id == *id)).collect();
    let mut unsupported: Vec<Unresolved> = missing_candidates
        .iter()
        .map(|candidate_id| Unresolved {
            code: "CANDIDATE_NOT_FOUND".to_string(),
            message: "Declared candidate was not found in active source".to_string(),
            path: None,
            candidate_id: Some((*candidate_id).clone()),
            provenance: None,
            details: None,
        })
        .collect();
    let inherent_pool = adapter_id == AdapterId::DirectRandom || adapter_id == AdapterId::EventMeanTimeToHappen;
    if local_categorical_pool && complete_local_pool_ids.is_none() {
        let selected_keys: IndexSet<String> = candidates.iter().map(|candidate| pool_key(adapter_id, candidate)).collect();
        if selected_keys.len() == 1 {
            let selected_key = &selected_keys[0];
            complete_local_pool_ids =
                Some(candidates_before_explicit_pool_ids.iter().filter(|(_, key)| key == selected_key).map(|(id, _)| id.clone()).collect());
        } else {
            unsupported.push(Unresolved {
                code: "MULTIPLE_CATEGORICAL_POOLS".to_string(),
                message: "Select one event-option or random-list pool before requesting normalized probabilities".to_string(),
                path: None,
                candidate_id: None,
                provenance: None,
                details: None,
            });
        }
    }
    let local_pool_complete =
        complete_local_pool_ids.as_ref().is_some_and(|ids| ids.len() == candidates.len() && candidates.iter().all(|candidate| ids.contains(&candidate.id)));
    let pool_complete = missing_candidates.is_empty()
        && (inherent_pool
            || (local_categorical_pool && local_pool_complete)
            || (!local_categorical_pool && !candidate_pool.is_empty() && candidates.len() == candidate_pool.len()));
    Ok(WeightedSurface {
        id: source.identifier.clone().or_else(|| source.path.clone()).unwrap_or_else(|| format!("{}-workspace-scan", adapter_id.as_str())),
        adapter: probability_adapter(adapter_id).clone(),
        candidates,
        pool_complete,
        source_revision: source_revision.to_string(),
        source_hash: source_hash_of(&contexts),
        files_scanned: contexts.iter().map(|context| context.doc.path.to_string()).collect(),
        unsupported,
    })
}

/// `poolKey`: `String(metadata.eventId)` for event options, `String(metadata.randomListId)` for lists.
fn pool_key(adapter_id: AdapterId, candidate: &WeightedCandidate<'_>) -> String {
    js_string(candidate.metadata.get(if adapter_id == AdapterId::EventOptionAiChance { "eventId" } else { "randomListId" }))
}

// ----------------------------------------------------------------------------------------------
// Adapter choice (pure helpers of probability/service.ts)
// ----------------------------------------------------------------------------------------------

/// `resolveSourceBackedAdapter`: the adapter a request means, refusing a request that is empty or
/// ambiguous. An explicit adapter is honoured or refused; running another one would answer a
/// different question than the one asked.
pub fn resolve_source_backed_adapter<'a, 't: 'a>(
    corpus: &'a Corpus<'t>,
    source_revision: &str,
    source: &SourceInput,
    inline: Option<&'a SourceDocument<'a>>,
    candidate_pool: &[String],
    requested: Option<AdapterId>,
) -> Result<AdapterId, ServiceError> {
    if let Some(requested) = requested.filter(|requested| *requested != AdapterId::CustomWeightedPool) {
        match discover_weighted_surface(corpus, source_revision, requested, source, inline, candidate_pool) {
            Ok(_) => return Ok(requested),
            Err(error) if error.code == "PROBABILITY_SURFACE_EMPTY" || error.code == "PROBABILITY_IDENTIFIER_NOT_FOUND" => {
                let alternatives: Vec<WeightedSurfaceInventoryEntry> =
                    inventory_weighted_surfaces(corpus, source_revision, source, inline, candidate_pool, None)?
                        .adapters
                        .into_iter()
                        .filter(|entry| entry.candidate_count > 0)
                        .collect();
                let suffix = if alternatives.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; adapters with weighted blocks here: {}",
                        alternatives.iter().map(|entry| entry.adapter_id.as_str()).collect::<Vec<_>>().join(", ")
                    )
                };
                return Err(ServiceError::new(
                    &error.code,
                    format!("Adapter {} found no matching weighted blocks in this source{suffix}", requested.as_str()),
                    details(vec![
                        ("requestedAdapter", Value::from(requested.as_str())),
                        ("source", json!(source)),
                        ("candidatePool", json!(candidate_pool)),
                        ("availableAdapters", json!(alternatives)),
                    ]),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    let inventory = inventory_weighted_surfaces(corpus, source_revision, source, inline, candidate_pool, None)?;
    let mut viable: Vec<WeightedSurfaceInventoryEntry> = inventory
        .adapters
        .iter()
        .filter(|entry| {
            entry.candidate_count > 0
                && (source.identifier.is_none() || entry.identifier_match_count > 0)
                && (candidate_pool.is_empty() || entry.candidate_pool_match_count > 0)
        })
        .cloned()
        .collect();
    viable.sort_by(|left, right| {
        right
            .identifier_match_count
            .cmp(&left.identifier_match_count)
            .then(right.candidate_pool_match_count.cmp(&left.candidate_pool_match_count))
            .then(right.candidate_count.cmp(&left.candidate_count))
            .then_with(|| compare_code_units(left.adapter_id.as_str(), right.adapter_id.as_str()))
    });
    let requested_json = requested.map(|requested| Value::from(requested.as_str()));
    let mut pairs: Vec<(&str, Value)> = Vec::new();
    if let Some(requested_json) = requested_json {
        pairs.push(("requestedAdapter", requested_json));
    }
    pairs.push(("source", json!(source)));
    if viable.len() == 1 {
        return Ok(viable[0].adapter_id);
    }
    if viable.is_empty() {
        pairs.push(("candidatePool", json!(candidate_pool)));
        pairs.push(("availableAdapters", json!(inventory.adapters.iter().filter(|entry| entry.candidate_count > 0).collect::<Vec<_>>())));
        return Err(ServiceError::new("PROBABILITY_SURFACE_EMPTY", "No weighted blocks matched this request", details(pairs)));
    }
    pairs.push(("matchingAdapters", json!(viable)));
    Err(ServiceError::new(
        "PROBABILITY_ADAPTER_AMBIGUOUS",
        "Several weighted adapters match this source; select one adapter or narrow the source by identifier or line",
        details(pairs),
    ))
}

/// `missingScenarioInputs`: the scenario inputs the unresolved items ask for, sorted.
pub fn missing_scenario_inputs(unresolved: &[Unresolved]) -> Vec<String> {
    let mut inputs: IndexSet<String> = IndexSet::new();
    for item in unresolved {
        if let Some(Value::String(input)) = item.details.as_ref().and_then(|details| details.get("scenarioInput")) {
            inputs.insert(input.clone());
            continue;
        }
        let Some(path) = &item.path else { continue };
        let value_input = item.code == "VALUE_UNRESOLVED" && !path.starts_with('@') && !path.starts_with("constant:");
        let external_factor = item.code == "FOCUS_EXTERNAL_FACTORS_UNDECLARED" || item.code == "TECHNOLOGY_EXTERNAL_FACTORS_UNDECLARED";
        if value_input || external_factor {
            inputs.insert(path.clone());
        }
    }
    let mut sorted: Vec<String> = inputs.into_iter().collect();
    sorted.sort_by(|left, right| compare_code_units(left, right));
    sorted
}

/// `blockingInspectionUnresolved`: what keeps a candidate from being evaluated. The arguments are
/// the fields of the TypeScript `ExactCandidateEvaluation` it reads.
pub fn blocking_inspection_unresolved(
    eligibility: TriState,
    eligibility_unresolved: &[Unresolved],
    value_unresolved: &[Unresolved],
    external_unresolved: &[Unresolved],
) -> Vec<Unresolved> {
    match eligibility {
        TriState::False => Vec::new(),
        TriState::Unresolved => eligibility_unresolved.iter().chain(external_unresolved).cloned().collect(),
        TriState::True => value_unresolved.iter().chain(external_unresolved).cloned().collect(),
    }
}

#[cfg(test)]
#[path = "source_analysis_tests.rs"]
mod tests;
