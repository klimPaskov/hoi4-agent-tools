//! Map references in script: the states, provinces and strategic regions that events, focuses,
//! decisions, scripted helpers, on-actions, ideas, country and unit history, and AI areas name by
//! number, plus the continents scripts name. Map edits use this to find references a split, merge,
//! removal or renumbering leaves dangling, and to rewrite them, including in game files the mod
//! overrides.
//!
//! Ported from `src/hoi4_agent_tools/map/references.ts` (packet at5-map-refs). Differences from
//! the TypeScript, all forced by the borrowed Rust reader:
//!
//! - A reference holds no document. It names its file by index into the slice given to
//!   [`collect_map_script_references`], and its number and assignment by byte [`Span`]s into the
//!   decoded text of that file (the reader's offsets, not UTF-16 offsets), with the TypeScript
//!   `nodeLocation` already computed as `location`.
//! - `planReferenceRemap` gets the rewriting callback as a closure over a [`RemapDocument`]
//!   (path, original bytes, decoded text, newline style) and the replacements in byte offsets of
//!   that text.
//! - An id wider than an `i64` is kept as `i64::MAX` (the TypeScript holds it as a rounded double
//!   that no map defines either).
//! - The TypeScript regular expressions are written out by hand (lookbehinds and the `iu` flags
//!   included), so the crate needs no regular expression engine here.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation, SourcePosition};
use hoi4_core::files::{RootKind, ScannedFile};
use hoi4_engine::symbol_index::reader::{self, Assignment, Block, Entry, Value as Node};
use serde::Serialize;
use serde_json::{Value, json};

use crate::model::{MapError, MapIndex};
use crate::parse::script::{Script, diagnostic, with_script};

/// What a reference names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MapReferenceEntity {
    State,
    Province,
    StrategicRegion,
}

impl MapReferenceEntity {
    /// The TypeScript string: `state`, `province` or `strategic-region`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Province => "province",
            Self::StrategicRegion => "strategic-region",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "state" => Some(Self::State),
            "province" => Some(Self::Province),
            "strategic-region" => Some(Self::StrategicRegion),
            _ => None,
        }
    }
}

/// How a reference names its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MapReferenceForm {
    /// `owns_state = 64`
    Field,
    /// `64 = { add_core_of = ROOT }`: a numeric key opens a state scope
    Scope,
    /// `strategic_regions = { 12 13 }`
    List,
}

impl MapReferenceForm {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Field => "field",
            Self::Scope => "scope",
            Self::List => "list",
        }
    }
}

/// A byte range of a file's decoded text (the reader's `start` and `end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// `MapScriptReference`.
#[derive(Clone, Debug)]
pub struct MapScriptReference {
    pub entity: MapReferenceEntity,
    pub id: i64,
    pub key: String,
    pub form: MapReferenceForm,
    /// Index of the file in the slice given to the collecting function.
    pub file: usize,
    /// The number itself: the scalar value, list item, or scope key.
    pub node: Span,
    /// The enclosing assignment, which a one-to-many remap duplicates.
    pub assignment: Span,
    /// `nodeLocation(document, node)`.
    pub location: SourceLocation,
}

/// Folders whose script names map entities by number.
pub const MAP_REFERENCE_SCRIPT_PATTERNS: [&str; 13] = [
    "events/**/*.txt",
    "common/national_focus/**/*.txt",
    "common/decisions/**/*.txt",
    "common/scripted_effects/**/*.txt",
    "common/scripted_triggers/**/*.txt",
    "common/on_actions/**/*.txt",
    "common/ideas/**/*.txt",
    "common/characters/**/*.txt",
    "common/ai_strategy/**/*.txt",
    "common/ai_areas/**/*.txt",
    "history/countries/**/*.txt",
    "history/units/**/*.txt",
    "common/country_tags/*.txt",
];

/// The characters a JavaScript `iu` regular expression matches ASCII letters with: ASCII case,
/// plus the long s (U+017F) and the Kelvin sign (U+212A), whose simple case folding is ASCII.
fn fold(c: char) -> char {
    match c {
        '\u{17F}' => 's',
        '\u{212A}' => 'k',
        c => c.to_ascii_lowercase(),
    }
}

/// The text after `literal` when `text` starts with it, compared as the `iu` flags compare.
fn strip_ci<'a>(text: &'a str, literal: &str) -> Option<&'a str> {
    let mut at = 0;
    for expected in literal.chars() {
        let c = text[at..].chars().next()?;
        if fold(c) != expected {
            return None;
        }
        at += c.len_utf8();
    }
    Some(&text[at..])
}

/// `rest` is `<stem>.txt` (case-insensitive, at the very end) with a non-empty stem that holds no
/// character `forbidden` rejects: the tail of `.+\.txt$` and `[^/]+\.txt$`.
fn txt_tail(rest: &str, forbidden: impl Fn(char) -> bool) -> bool {
    let bytes = rest.as_bytes();
    if bytes.len() < 4 || !bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".txt") {
        return false;
    }
    // The last four bytes are ASCII, so the cut is a character boundary.
    let stem = &rest[..rest.len() - 4];
    !stem.is_empty() && !stem.chars().any(forbidden)
}

fn slashed(path: &str) -> String {
    path.replace('\\', "/")
}

const SCRIPT_FOLDERS: [&str; 12] = [
    "events/",
    "common/national_focus/",
    "common/decisions/",
    "common/scripted_effects/",
    "common/scripted_triggers/",
    "common/on_actions/",
    "common/ideas/",
    "common/characters/",
    "common/ai_strategy/",
    "common/ai_areas/",
    "history/countries/",
    "history/units/",
];

/// `.` of a JavaScript regular expression without the `s` flag.
fn is_line_terminator(c: char) -> bool {
    reader::is_js_line_terminator(c)
}

/// `mapReferenceScriptFile`: `SCRIPT_FILE` of the TypeScript.
pub fn map_reference_script_file(relative_path: &str) -> bool {
    let path = slashed(relative_path);
    SCRIPT_FOLDERS
        .iter()
        .any(|folder| strip_ci(&path, folder).is_some_and(|rest| txt_tail(rest, is_line_terminator)))
}

/// `CONTINENT_SCRIPT_FILE`.
fn continent_script_file(relative_path: &str) -> bool {
    let path = slashed(relative_path);
    ["common/", "events/", "history/countries/", "portraits/"]
        .iter()
        .any(|folder| strip_ci(&path, folder).is_some_and(|rest| txt_tail(rest, is_line_terminator)))
}

/// `/^common\/country_tags\/[^/]+\.txt$/iu`.
fn country_tag_file(relative_path: &str) -> bool {
    let path = slashed(relative_path);
    strip_ci(&path, "common/country_tags/").is_some_and(|rest| txt_tail(rest, |c| c == '/'))
}

const STATE_FIELD_KEYS: [&str; 18] = [
    "state",
    "state_id",
    "start_state",
    "target_state",
    "owns_state",
    "controls_state",
    "has_full_control_of_state",
    "transfer_state",
    "transfer_state_to",
    "set_state_controller",
    "add_state_core",
    "add_state_claim",
    "remove_state_core",
    "remove_state_claim",
    "to_state",
    "border_state",
    "capital",
    "has_naval_invasion_against_state",
];
const PROVINCE_FIELD_KEYS: [&str; 10] = [
    "province",
    "province_id",
    "start_province",
    "target_province",
    "controls_province",
    "set_province_controller",
    "reset_province_name",
    "goto_province",
    "prioritize_location",
    "to_province",
];
const REGION_FIELD_KEYS: [&str; 4] = ["strategic_region", "strategic_region_id", "region", "area"];

/// Blocks whose `id = <province>` children name provinces: `province = { id = 500 }`.
fn province_id_block(key: &str) -> bool {
    matches!(key, "province" | "provinces" | "set_province_name")
}

/// Blocks that list states by number: `random_state = { prioritize = { 64 65 } }`.
fn state_list_block(key: &str) -> bool {
    key == "prioritize"
}

/// Blocks whose numeric keys are weights, not state scopes.
fn weighted_block(key: &str) -> bool {
    matches!(key, "random_list" | "random_events" | "random")
}

/// Keys whose meaning depends on the folder they appear in.
fn folder_field_entity(relative_path: &str, key: &str) -> Option<MapReferenceEntity> {
    let normalized = slashed(relative_path).to_lowercase();
    if normalized.starts_with("history/countries/") && key == "capital" {
        return Some(MapReferenceEntity::State);
    }
    if normalized.starts_with("history/units/") && (key == "location" || key == "base") {
        return Some(MapReferenceEntity::Province);
    }
    None
}

fn field_entity(relative_path: &str, key: &str) -> Option<MapReferenceEntity> {
    if let Some(by_folder) = folder_field_entity(relative_path, key) {
        return Some(by_folder);
    }
    if STATE_FIELD_KEYS.contains(&key) {
        Some(MapReferenceEntity::State)
    } else if PROVINCE_FIELD_KEYS.contains(&key) {
        Some(MapReferenceEntity::Province)
    } else if REGION_FIELD_KEYS.contains(&key) {
        Some(MapReferenceEntity::StrategicRegion)
    } else {
        None
    }
}

/// `/^\d+$/u`.
fn is_number(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

/// `Number(value)` of a digit string; wider than an `i64` becomes `i64::MAX`.
fn number_of(value: &str) -> i64 {
    value.parse::<i64>().unwrap_or(i64::MAX)
}

/// Keys that take exactly one value, such as `capital = 64` or the `state` argument of an effect.
/// Copying them for a second state would give the same block two values, and deleting them would
/// leave an incomplete command, so a remap changes them only to a single new target and leaves
/// them for review when their state has no successor.
const SINGLE_VALUED_KEYS: [&str; 19] = [
    "state",
    "state_id",
    "capital",
    "to_state",
    "border_state",
    "start_state",
    "target_state",
    "province",
    "province_id",
    "start_province",
    "target_province",
    "to_province",
    "goto_province",
    "prioritize_location",
    "strategic_region",
    "strategic_region_id",
    "region",
    "area",
    "set_province_name.id",
];

/// `singleValuedReference`.
pub fn single_valued_reference(reference: &MapScriptReference) -> bool {
    reference.form == MapReferenceForm::Field && SINGLE_VALUED_KEYS.contains(&reference.key.as_str())
}

/// `CollectedMapReferences.unparsable` entry: a script file whose syntax errors make its
/// references uncertain.
#[derive(Clone, Debug)]
pub struct UnparsableScript {
    /// Index of the file in the slice given to the collecting function.
    pub file: usize,
    pub diagnostics: Vec<Diagnostic>,
}

/// `CollectedMapReferences`.
#[derive(Clone, Debug, Default)]
pub struct CollectedMapReferences {
    pub references: Vec<MapScriptReference>,
    pub unparsable: Vec<UnparsableScript>,
}

struct Context<'c> {
    file: usize,
    relative_path: &'c str,
    ai_areas: bool,
    out: &'c mut Vec<MapScriptReference>,
}

#[allow(clippy::too_many_arguments)]
fn push(
    script: &Script<'_>,
    ctx: &mut Context<'_>,
    entity: MapReferenceEntity,
    id: i64,
    key: String,
    form: MapReferenceForm,
    node: (u32, u32),
    assignment: (u32, u32),
) {
    ctx.out.push(MapScriptReference {
        entity,
        id,
        key,
        form,
        file: ctx.file,
        node: Span { start: node.0 as usize, end: node.1 as usize },
        assignment: Span { start: assignment.0 as usize, end: assignment.1 as usize },
        location: script.location(node.0, node.1, None),
    });
}

fn visit_entry(script: &Script<'_>, ctx: &mut Context<'_>, entry: &Entry<'_>, weighted: bool) {
    match entry {
        Entry::Block(block) => {
            for child in &block.entries {
                visit_entry(script, ctx, child, weighted);
            }
        }
        Entry::Scalar(_) => {}
        Entry::Assignment(assignment) => visit_assignment(script, ctx, assignment, weighted),
    }
}

fn visit_assignment(script: &Script<'_>, ctx: &mut Context<'_>, entry: &Assignment<'_>, weighted: bool) {
    let key: &str = &entry.key.value;
    let whole = (entry.key.start, entry.end());
    match &entry.value {
        Node::Block(block) => {
            if !weighted && is_number(key) && !ctx.ai_areas {
                push(
                    script,
                    ctx,
                    MapReferenceEntity::State,
                    number_of(key),
                    key.to_string(),
                    MapReferenceForm::Scope,
                    (entry.key.start, entry.key.end),
                    whole,
                );
            }
            let list_entity = if ctx.ai_areas && key == "strategic_regions" { Some(MapReferenceEntity::StrategicRegion) } else { None };
            let listed = list_entity.or(if state_list_block(key) { Some(MapReferenceEntity::State) } else { None });
            if let Some(listed) = listed {
                for item in &block.entries {
                    if let Entry::Scalar(scalar) = item
                        && is_number(&scalar.value)
                    {
                        push(
                            script,
                            ctx,
                            listed,
                            number_of(&scalar.value),
                            key.to_string(),
                            MapReferenceForm::List,
                            (scalar.start, scalar.end),
                            whole,
                        );
                    }
                }
            }
            if province_id_block(key) {
                for child in &block.entries {
                    if let Entry::Assignment(child) = child
                        && child.key.value == "id"
                        && let Node::Scalar(value) = &child.value
                        && is_number(&value.value)
                    {
                        // Several ids may sit in one block, so a copy or a removal acts on the id line.
                        let enclosing = if key == "set_province_name" { whole } else { (child.key.start, child.end()) };
                        push(
                            script,
                            ctx,
                            MapReferenceEntity::Province,
                            number_of(&value.value),
                            format!("{key}.id"),
                            MapReferenceForm::Field,
                            (value.start, value.end),
                            enclosing,
                        );
                    }
                }
            }
            let child_weighted = weighted_block(key);
            for child in &block.entries {
                visit_entry(script, ctx, child, child_weighted);
            }
        }
        Node::Scalar(value) => {
            if !is_number(&value.value) {
                return;
            }
            let Some(entity) = field_entity(ctx.relative_path, key) else { return };
            let id = number_of(&value.value);
            // State ids start at 1: `state = 0` (usually `NOT = { state = 0 }`) tests for a valid state.
            if entity == MapReferenceEntity::State && id == 0 {
                return;
            }
            push(script, ctx, entity, id, key.to_string(), MapReferenceForm::Field, (value.start, value.end), whole);
        }
    }
}

/// The active files `accept` takes, in load order then display path.
fn active_files<F: Borrow<ScannedFile>>(files: &[F], accept: &dyn Fn(&str) -> bool) -> Vec<usize> {
    let mut active: Vec<usize> = (0..files.len())
        .filter(|&i| {
            let file: &ScannedFile = files[i].borrow();
            file.shadowed_by.is_none() && accept(&file.relative_path)
        })
        .collect();
    active.sort_by(|&left, &right| {
        let (left, right): (&ScannedFile, &ScannedFile) = (files[left].borrow(), files[right].borrow());
        left.load_order.cmp(&right.load_order).then_with(|| compare_code_units(&left.display_path, &right.display_path))
    });
    active
}

/// `collectMapScriptReferences`: every numbered map reference in the active (unshadowed) script
/// files given. `accept` picks the script files read; `None` takes the folders of
/// [`MAP_REFERENCE_SCRIPT_PATTERNS`] ([`map_reference_script_file`]).
pub fn collect_map_script_references<F: Borrow<ScannedFile>>(
    files: &[F],
    accept: Option<&dyn Fn(&str) -> bool>,
) -> CollectedMapReferences {
    let accept: &dyn Fn(&str) -> bool = accept.unwrap_or(&map_reference_script_file);
    let mut collected = CollectedMapReferences::default();
    for index in active_files(files, accept) {
        let file: &ScannedFile = files[index].borrow();
        with_script(&file.bytes, &file.display_path, |script| {
            let diagnostics = script.diagnostics();
            if diagnostics.iter().any(|d| d.severity.blocks()) {
                collected.unparsable.push(UnparsableScript { file: index, diagnostics });
            }
            let ai_areas = slashed(&file.relative_path).to_lowercase().starts_with("common/ai_areas/");
            let mut ctx = Context { file: index, relative_path: &file.relative_path, ai_areas, out: &mut collected.references };
            for entry in &script.root().entries {
                visit_entry(script, &mut ctx, entry, false);
            }
        });
    }
    collected
}

fn root_kind_name(kind: RootKind) -> &'static str {
    match kind {
        RootKind::Mod => "mod",
        RootKind::Game => "game",
        RootKind::Dlc => "dlc",
        RootKind::Dependency => "dependency",
        RootKind::Artifact => "artifact",
        RootKind::Cache => "cache",
        RootKind::Fixture => "fixture",
    }
}

fn owned_root(kind: RootKind) -> bool {
    kind == RootKind::Mod || kind == RootKind::Fixture
}

/// `missingMapReferenceDiagnostics`: references that name an entity the map does not define.
/// `exists` answers whether the map defines an id of an entity kind.
pub fn missing_map_reference_diagnostics<F: Borrow<ScannedFile>>(
    files: &[F],
    references: &[MapScriptReference],
    exists: &dyn Fn(MapReferenceEntity, i64) -> bool,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for reference in references {
        if exists(reference.entity, reference.id) {
            continue;
        }
        let file: &ScannedFile = files[reference.file].borrow();
        let owned = owned_root(file.root_kind);
        let details = json!({
            "entity": reference.entity.as_str(),
            "id": reference.id,
            "key": reference.key,
            "form": reference.form.as_str(),
            "layer": root_kind_name(file.root_kind),
        });
        if reference.entity == MapReferenceEntity::State
            && reference.form == MapReferenceForm::List
            && state_list_block(&reference.key)
            && exists(MapReferenceEntity::Province, reference.id)
        {
            // The game's documentation gives `prioritize` state ids only; a province id there (vanilla
            // pairs a state with a port, `prioritize = { 521 7564 }`) is a separate, milder finding.
            diagnostics.push(diagnostic(
                "MAP_SCRIPT_PRIORITIZE_PROVINCE",
                if owned { Severity::Warning } else { Severity::Info },
                Category::Map,
                format!(
                    "{} lists {} in prioritize, which the map defines as a province, not a state; the effects documentation gives prioritize state ids only",
                    file.relative_path, reference.id
                ),
                Some(reference.location.clone()),
                Some(details),
            ));
            continue;
        }
        diagnostics.push(diagnostic(
            "MAP_SCRIPT_REFERENCE_MISSING",
            if owned { Severity::Error } else { Severity::Warning },
            Category::Map,
            format!(
                "{} names {} {} ({}), which the map does not define; remap it with map_rewrite remap_map_references",
                file.relative_path,
                reference.entity.as_str(),
                reference.id,
                reference.key
            ),
            Some(reference.location.clone()),
            Some(details),
        ));
    }
    diagnostics
}

/// `ReferenceRemapRequest.readOnlySources`: game and dependency files cannot be edited; override
/// copies them into the mod.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnlySources {
    Refuse,
    Override,
}

/// One `mapping` entry: `to` null removes the reference's assignment; a list duplicates it once
/// per target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemapEntry {
    pub from: i64,
    /// `None` is a removal; a single number is `Some(vec![n])`.
    pub to: Option<Vec<i64>>,
}

/// `ReferenceRemapRequest`.
#[derive(Clone, Debug)]
pub struct ReferenceRemapRequest {
    pub entity: MapReferenceEntity,
    pub mapping: Vec<RemapEntry>,
    pub read_only_sources: ReadOnlySources,
    pub path_prefixes: Vec<String>,
}

/// `ReferenceRemapPlan.files` entry.
#[derive(Clone, Debug)]
pub struct RemappedFile {
    pub relative_path: String,
    pub content: Vec<u8>,
    pub overrides_read_only: bool,
}

/// `ReferenceRemapPlan.unchanged` entry: a single-valued reference left for review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnchangedReference {
    pub relative_path: String,
    pub line: u32,
    pub key: String,
    pub id: i64,
}

/// `ReferenceRemapPlan`.
#[derive(Clone, Debug, Default)]
pub struct ReferenceRemapPlan {
    pub files: Vec<RemappedFile>,
    pub rewritten: usize,
    pub duplicated: usize,
    pub removed: usize,
    /// Single-valued references left for review: they have no single successor.
    pub unchanged: Vec<UnchangedReference>,
}

/// `ReplacementLike`, in byte offsets of the decoded text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplacementLike {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub description: String,
}

/// The document a remap rewrites: what the TypeScript callback reads from its `SourceDocument`.
pub struct RemapDocument<'a> {
    /// Display path of the file.
    pub path: &'a str,
    /// The file's original bytes.
    pub bytes: &'a [u8],
    /// The decoded text every offset indexes.
    pub text: &'a str,
    /// The file's first newline style (`detectNewline`).
    pub newline: &'static str,
}

/// `detectNewline`.
fn detect_newline(text: &str) -> &'static str {
    let bytes = text.as_bytes();
    let crlf = bytes.windows(2).position(|w| w == b"\r\n");
    let lf = bytes.iter().position(|&b| b == b'\n');
    let cr = bytes.iter().position(|&b| b == b'\r');
    if let Some(c) = crlf
        && lf.is_none_or(|l| c <= l)
    {
        return "\r\n";
    }
    if lf.is_some() {
        "\n"
    } else if cr.is_some() {
        "\r"
    } else {
        "\n"
    }
}

/// `indentBefore`: the tabs and spaces between the line start and `offset`.
fn indent_before(text: &str, offset: usize) -> &str {
    let bytes = text.as_bytes();
    // `lastIndexOf(x, max(0, offset - 1))` looks at indexes up to and including that one.
    let last = offset.saturating_sub(1);
    let upto = if bytes.is_empty() { 0 } else { (last + 1).min(bytes.len()) };
    let found = bytes[..upto].iter().rposition(|&b| b == b'\n' || b == b'\r');
    let line_start = found.map_or(0, |i| i + 1);
    if line_start > offset {
        return "";
    }
    let before = &text[line_start..offset];
    let width = before.bytes().take_while(|&b| b == b'\t' || b == b' ').count();
    &before[..width]
}

fn within(node: Span, range: Span) -> bool {
    node.start >= range.start && node.end <= range.end
}

/// `(?<![\w.])(?:<keys>)(?![\w.])` over the latin1 text of a file: whether a mapped number
/// appears as a whole token, so only the scripts that mention one are parsed.
fn mentions_mapped_number(bytes: &[u8], keys: &[String]) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    let (digit_keys, other_keys): (Vec<&String>, Vec<&String>) = keys.iter().partition(|key| is_number(key));
    if !digit_keys.is_empty() {
        let wanted: HashSet<&[u8]> = digit_keys.iter().map(|key| key.as_bytes()).collect();
        // A digit-only key matches exactly a whole maximal run of word characters and dots.
        let mut at = 0;
        while at < bytes.len() {
            if !word(bytes[at]) {
                at += 1;
                continue;
            }
            let start = at;
            while at < bytes.len() && word(bytes[at]) {
                at += 1;
            }
            if wanted.contains(&bytes[start..at]) {
                return true;
            }
        }
    }
    other_keys.iter().any(|key| {
        let needle = key.as_bytes();
        !needle.is_empty()
            && bytes.windows(needle.len()).enumerate().any(|(at, window)| {
                window == needle
                    && (at == 0 || !word(bytes[at - 1]))
                    && bytes.get(at + needle.len()).is_none_or(|&next| !word(next))
            })
    })
}

fn lowered_prefix_match(path: &str, prefixes: &[String]) -> bool {
    prefixes.is_empty() || {
        let lowered = slashed(path).to_lowercase();
        prefixes.iter().any(|prefix| lowered.starts_with(prefix.as_str()))
    }
}

/// `planReferenceRemap`: rewrite the references of one entity kind after a map change. Each
/// mapped number is replaced; a reference mapped to several targets keeps its first target and
/// gains a copy of its whole assignment for each further target (so `64 = { add_core_of = ROOT }`
/// becomes one block per successor state); a reference mapped to null loses its assignment.
///
/// `replace` applies the replacements to a document and returns the new file bytes
/// (`applyReplacements`); its errors pass through.
pub fn plan_reference_remap(
    files: &[ScannedFile],
    request: &ReferenceRemapRequest,
    replace: &mut dyn FnMut(&RemapDocument<'_>, &[ReplacementLike]) -> Result<Vec<u8>, MapError>,
) -> Result<ReferenceRemapPlan, MapError> {
    // The TypeScript `Map` keeps the last entry of a repeated `from`.
    let mut mapping: HashMap<i64, Option<Vec<i64>>> = HashMap::new();
    for entry in &request.mapping {
        mapping.insert(entry.from, entry.to.clone());
    }
    let prefixes: Vec<String> = request.path_prefixes.iter().map(|prefix| slashed(prefix).to_lowercase()).collect();
    // Parse only the scripts that mention a mapped number at all; a large mod has thousands.
    let keys: Vec<String> = mapping.keys().map(i64::to_string).collect();
    let mut plan = ReferenceRemapPlan::default();
    if keys.is_empty() {
        // The expression `(?:)` matches almost every file, but nothing maps, so nothing is selected.
        return Ok(plan);
    }
    let candidates: Vec<&ScannedFile> = files
        .iter()
        .filter(|file| map_reference_script_file(&file.relative_path) && mentions_mapped_number(&file.bytes, &keys))
        .collect();
    let collected = collect_map_script_references(&candidates, None);
    let references = &collected.references;
    let selected: Vec<usize> = (0..references.len())
        .filter(|&i| {
            let reference = &references[i];
            reference.entity == request.entity
                && mapping.contains_key(&reference.id)
                && lowered_prefix_match(&candidates[reference.file].relative_path, &prefixes)
        })
        .collect();
    let selected_files: HashSet<usize> = selected.iter().map(|&i| references[i].file).collect();
    let blocked: Vec<&UnparsableScript> = collected.unparsable.iter().filter(|u| selected_files.contains(&u.file)).collect();
    if !blocked.is_empty() {
        return Err(MapError::new(
            "MAP_EXTERNAL_SCRIPT_PARSE_BLOCKED",
            "A script with map references has syntax errors; fix them before remapping",
            json!({ "files": blocked.iter().take(20).map(|u| candidates[u.file].relative_path.clone()).collect::<Vec<_>>() }),
        ));
    }
    let mut read_only: Vec<String> = selected
        .iter()
        .map(|&i| candidates[references[i].file])
        .filter(|file| !owned_root(file.root_kind))
        .map(|file| file.relative_path.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    read_only.sort_by(|a, b| compare_code_units(a, b));
    if !read_only.is_empty() && request.read_only_sources != ReadOnlySources::Override {
        return Err(MapError::new(
            "MAP_EXTERNAL_REFERENCE_READ_ONLY",
            format!(
                "{} game or dependency file(s) reference the remapped {}s; set readOnlySources to override to copy them into the mod with the references changed",
                read_only.len(),
                request.entity.as_str()
            ),
            json!({ "files": read_only.iter().take(20).collect::<Vec<_>>(), "total": read_only.len() }),
        ));
    }
    // Group by file in first-seen order, then by relative path.
    let mut order: Vec<usize> = Vec::new();
    let mut by_file: HashMap<usize, Vec<usize>> = HashMap::new();
    for &i in &selected {
        let file = references[i].file;
        if !by_file.contains_key(&file) {
            order.push(file);
        }
        by_file.entry(file).or_default().push(i);
    }
    order.sort_by(|&l, &r| compare_code_units(&candidates[l].relative_path, &candidates[r].relative_path));

    let targets_of = |id: i64| -> Option<&Vec<i64>> { mapping.get(&id).and_then(Option::as_ref) };
    let target_count = |id: i64| -> usize { targets_of(id).map_or(0, Vec::len) };
    let first_target = |id: i64| -> String {
        // The TypeScript prints `undefined` for a mapping to an empty list.
        targets_of(id).and_then(|targets| targets.first()).map_or_else(|| "undefined".to_string(), i64::to_string)
    };
    for file_index in order {
        let file = candidates[file_index];
        let (decoded, _) = reader::decode(&file.bytes);
        let text: &str = &decoded;
        let file_references: Vec<&MapScriptReference> = by_file[&file_index].iter().map(|&i| &references[i]).collect();
        // A list item is removed or extended on its own; any other reference acts on its assignment.
        let removed_ranges: Vec<Span> = file_references
            .iter()
            .filter(|r| matches!(mapping.get(&r.id), Some(None)) && !single_valued_reference(r))
            .map(|r| if r.form == MapReferenceForm::List { r.node } else { r.assignment })
            .collect();
        let duplicating: Vec<usize> = (0..file_references.len())
            .filter(|&i| {
                let r = file_references[i];
                r.form != MapReferenceForm::List && !single_valued_reference(r) && target_count(r.id) > 1
            })
            .collect();
        for reference in &file_references {
            if single_valued_reference(reference) && (matches!(mapping.get(&reference.id), Some(None)) || target_count(reference.id) > 1) {
                plan.unchanged.push(UnchangedReference {
                    relative_path: file.relative_path.clone(),
                    line: reference.location.start.line,
                    key: reference.key.clone(),
                    id: reference.id,
                });
            }
        }
        for &outer in &duplicating {
            for &inner in &duplicating {
                let (outer_ref, inner_ref) = (file_references[outer], file_references[inner]);
                if inner_ref.assignment != outer_ref.assignment && within(inner_ref.assignment, outer_ref.assignment) {
                    return Err(MapError::new(
                        "MAP_REFERENCE_REMAP_NESTED",
                        "A reference mapped to several targets lies inside another one; remap them in two operations",
                        json!({ "relativePath": file.relative_path, "outer": outer_ref.id, "inner": inner_ref.id }),
                    ));
                }
            }
        }
        // Point substitutions to each reference's first target, outside removed assignments.
        let points: Vec<usize> = (0..file_references.len())
            .filter(|&i| {
                let r = file_references[i];
                !matches!(mapping.get(&r.id), Some(None)) && !removed_ranges.iter().any(|&range| within(r.node, range))
            })
            .collect();
        let mut replacements: Vec<ReplacementLike> = points
            .iter()
            .map(|&i| {
                let r = file_references[i];
                ReplacementLike {
                    start: r.node.start,
                    end: r.node.end,
                    text: first_target(r.id),
                    description: format!("Remap {} {}", r.entity.as_str(), r.id),
                }
            })
            .collect();
        plan.rewritten += points.len();
        for &i in &points {
            let r = file_references[i];
            if !(r.form == MapReferenceForm::List && target_count(r.id) > 1) {
                continue;
            }
            let extra = &targets_of(r.id).map(Vec::as_slice).unwrap_or(&[])[1..];
            replacements.push(ReplacementLike {
                start: r.node.end,
                end: r.node.end,
                text: extra.iter().map(|target| format!(" {target}")).collect::<String>(),
                description: format!(
                    "Add {} {} beside {}",
                    r.entity.as_str(),
                    extra.iter().map(i64::to_string).collect::<Vec<_>>().join(", "),
                    r.id
                ),
            });
            plan.duplicated += extra.len();
        }
        // Removal of whole assignments; a nested removal is covered by the outermost one.
        for (at, &range) in removed_ranges.iter().enumerate() {
            let covered = removed_ranges.iter().enumerate().any(|(other_at, &other)| other_at != at && other != range && within(range, other));
            if covered {
                continue;
            }
            replacements.push(ReplacementLike {
                start: range.start,
                end: range.end,
                text: String::new(),
                description: "Remove a reference to a removed map entity".to_string(),
            });
            plan.removed += 1;
        }
        // Copies for further targets: the assignment's own text with every point substitution
        // inside it applied, and this reference set to the extra target.
        let newline = detect_newline(text);
        for &ref_at in &duplicating {
            let reference = file_references[ref_at];
            let assignment = reference.assignment;
            let targets: &[i64] = targets_of(reference.id).map(Vec::as_slice).unwrap_or(&[]);
            let inner_points: Vec<usize> = points
                .iter()
                .copied()
                .filter(|&p| p != ref_at && within(file_references[p].node, assignment))
                .collect();
            for &target in targets.iter().skip(1) {
                let mut substitutions: Vec<(Span, String)> = inner_points
                    .iter()
                    .map(|&p| (file_references[p].node, first_target(file_references[p].id)))
                    .collect();
                substitutions.push((reference.node, target.to_string()));
                substitutions.sort_by_key(|(node, _)| node.start);
                let mut pieces = String::new();
                let mut cursor = assignment.start;
                for (node, replacement) in &substitutions {
                    pieces.push_str(text.get(cursor..node.start).unwrap_or(""));
                    pieces.push_str(replacement);
                    cursor = node.end;
                }
                pieces.push_str(text.get(cursor..assignment.end).unwrap_or(""));
                replacements.push(ReplacementLike {
                    start: assignment.end,
                    end: assignment.end,
                    text: format!("{newline}{}{pieces}", indent_before(text, assignment.start)),
                    description: format!("Copy the {} reference for {target}", reference.entity.as_str()),
                });
                plan.duplicated += 1;
            }
        }
        let document = RemapDocument { path: &file.display_path, bytes: &file.bytes, text, newline };
        let content = replace(&document, &replacements)?;
        plan.files.push(RemappedFile {
            relative_path: file.relative_path.clone(),
            content,
            overrides_read_only: !owned_root(file.root_kind),
        });
    }
    Ok(plan)
}

/// `declaredCountryTags`: country tags declared in `common/country_tags`, or `None` when none
/// were scanned.
pub fn declared_country_tags<F: Borrow<ScannedFile>>(files: &[F]) -> Option<HashSet<String>> {
    let tag_files: Vec<&ScannedFile> = files
        .iter()
        .map(|file| -> &ScannedFile { file.borrow() })
        .filter(|file| file.shadowed_by.is_none() && country_tag_file(&file.relative_path))
        .collect();
    if tag_files.is_empty() {
        return None;
    }
    let mut tags = HashSet::new();
    for file in tag_files {
        with_script(&file.bytes, &file.display_path, |script| {
            for assignment in script.root().assignments() {
                if is_tag(&assignment.key.value) {
                    tags.insert(assignment.key.value.to_string());
                }
            }
        });
    }
    Some(tags)
}

/// `/^[A-Z0-9]{3}$/u`.
fn is_tag(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// One state of the map, as `mapScriptConsistency` reads it.
pub struct ConsistencyState<'a> {
    pub id: i64,
    pub owner: Option<&'a str>,
    pub controller: Option<&'a str>,
    pub cores: &'a [String],
    pub claims: &'a [String],
    /// Display path of the state file.
    pub path: &'a str,
}

/// `MapConsistencyIndex`: the part of the map index the consistency checks read.
pub struct ConsistencyView<'a> {
    pub source_files: &'a [ScannedFile],
    pub states: Vec<ConsistencyState<'a>>,
    pub has_state: &'a dyn Fn(i64) -> bool,
    /// The owner of a state the map defines (`statesById.get(id)?.owner`).
    pub state_owner: &'a dyn Fn(i64) -> Option<String>,
    pub has_definition: &'a dyn Fn(i64) -> bool,
    pub has_region: &'a dyn Fn(i64) -> bool,
}

/// What `mapScriptConsistency` returns.
#[derive(Clone, Debug)]
pub struct ScriptConsistency {
    pub diagnostics: Vec<Diagnostic>,
    pub references: usize,
    pub missing: usize,
}

fn start_of_file() -> SourceLocation {
    let at = SourcePosition { line: 1, column: 1, offset: 0 };
    SourceLocation { path: String::new(), start: at, end: at, symbol: None }
}

/// `/^([A-Z0-9]{3})\b/u` on the last path segment.
fn leading_tag(name: &str) -> Option<&str> {
    let head = name.get(..3)?;
    if !is_tag(head) {
        return None;
    }
    match name.as_bytes().get(3) {
        Some(b) if b.is_ascii_alphanumeric() || *b == b'_' => None,
        _ => Some(head),
    }
}

/// `/^history[/\\]countries[/\\]/iu`.
fn country_history_file(relative_path: &str) -> bool {
    let separator = |c: char| c == '/' || c == '\\';
    let Some(rest) = strip_ci(relative_path, "history") else { return false };
    let Some(rest) = rest.strip_prefix(separator) else { return false };
    let Some(rest) = strip_ci(rest, "countries") else { return false };
    rest.starts_with(separator)
}

/// `mapScriptConsistency`: checks that need the scripts around the map: references to states,
/// provinces and regions that do not exist, state owners, controllers, cores and claims with
/// undeclared tags, and country capitals in states the country does not own.
pub fn map_script_consistency_of(view: &ConsistencyView<'_>) -> ScriptConsistency {
    let collected = collect_map_script_references(view.source_files, None);
    let references = &collected.references;
    let mut diagnostics = missing_map_reference_diagnostics(view.source_files, references, &|entity, id| match entity {
        MapReferenceEntity::State => (view.has_state)(id),
        MapReferenceEntity::Province => (view.has_definition)(id),
        MapReferenceEntity::StrategicRegion => (view.has_region)(id),
    });
    let missing = diagnostics.iter().filter(|d| d.code == "MAP_SCRIPT_REFERENCE_MISSING").count();
    if let Some(tags) = declared_country_tags(view.source_files) {
        for state in &view.states {
            let mut used: Vec<(&str, &str)> = Vec::new();
            if let Some(owner) = state.owner {
                used.push(("owner", owner));
            }
            if let Some(controller) = state.controller {
                used.push(("controller", controller));
            }
            used.extend(state.cores.iter().map(|tag| ("core", tag.as_str())));
            used.extend(state.claims.iter().map(|tag| ("claim", tag.as_str())));
            for (role, tag) in used {
                if tags.contains(tag) {
                    continue;
                }
                let mut location = start_of_file();
                location.path = state.path.to_string();
                diagnostics.push(diagnostic(
                    "MAP_STATE_TAG_UNKNOWN",
                    Severity::Error,
                    Category::Map,
                    format!("State {} names {tag} as its {role}, but no common/country_tags file declares {tag}", state.id),
                    Some(location),
                    Some(json!({ "stateId": state.id, "tag": tag, "role": role })),
                ));
            }
        }
    }
    // Releasable countries keep capitals in states they do not own; only countries that start
    // with land must own their capital.
    let owners: HashSet<&str> = view.states.iter().filter_map(|state| state.owner).collect();
    for reference in references {
        if reference.form != MapReferenceForm::Field || reference.key != "capital" {
            continue;
        }
        let file = &view.source_files[reference.file];
        if !country_history_file(&file.relative_path) {
            continue;
        }
        let slashed_path = slashed(&file.relative_path);
        let name = slashed_path.split('/').next_back().unwrap_or("");
        let tag = leading_tag(name);
        let owner = (view.state_owner)(reference.id);
        let (Some(tag), Some(owner)) = (tag, owner) else { continue };
        if owner == tag || !owners.contains(tag) {
            continue;
        }
        diagnostics.push(diagnostic(
            "MAP_COUNTRY_CAPITAL_NOT_OWNED",
            Severity::Warning,
            Category::Map,
            format!("{tag} has its capital in state {}, which {owner} owns at the start", reference.id),
            Some(reference.location.clone()),
            Some(json!({ "tag": tag, "stateId": reference.id, "owner": owner })),
        ));
    }
    ScriptConsistency { diagnostics, references: references.len(), missing }
}

/// `mapScriptConsistency` on a built map index.
pub fn map_script_consistency(index: &MapIndex) -> ScriptConsistency {
    let has_state = |id: i64| index.has_state(id);
    let state_owner = |id: i64| index.state(id).and_then(|state| state.owner.clone());
    let has_definition = |id: i64| index.definition(id).is_some();
    let has_region = |id: i64| index.has_region(id);
    let states = index
        .states
        .iter()
        .map(|state| ConsistencyState {
            id: state.id,
            owner: state.owner.as_deref(),
            controller: state.controller.as_deref(),
            cores: &state.cores,
            claims: &state.claims,
            path: &state.path,
        })
        .collect();
    map_script_consistency_of(&ConsistencyView {
        source_files: &index.files,
        states,
        has_state: &has_state,
        state_owner: &state_owner,
        has_definition: &has_definition,
        has_region: &has_region,
    })
}

/// Folders whose scripts may name a continent: triggers and effects anywhere in `common`, events
/// and country history, the AI areas, and the portrait pools.
pub const CONTINENT_REFERENCE_SCRIPT_PATTERNS: [&str; 4] =
    ["common/**/*.txt", "events/**/*.txt", "history/countries/**/*.txt", "portraits/**/*.txt"];

/// How a script names a continent: `is_on_continent = europe`, `continent = europe` (the state
/// set of `any_state_in` and its effects), an AI area's `continents = { europe }`, or a portrait
/// pool's `continent = { name = europe }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContinentReferenceKind {
    IsOnContinent,
    Continent,
    AiArea,
    Portrait,
}

impl ContinentReferenceKind {
    /// The TypeScript string: `is_on_continent`, `continent`, `ai_area` or `portrait`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IsOnContinent => "is_on_continent",
            Self::Continent => "continent",
            Self::AiArea => "ai_area",
            Self::Portrait => "portrait",
        }
    }

    fn form(self) -> &'static str {
        match self {
            Self::IsOnContinent => "is_on_continent",
            Self::Continent => "continent",
            Self::AiArea => "an AI area's continents",
            Self::Portrait => "a portrait pool's continent",
        }
    }
}

/// `ContinentScriptReference`.
#[derive(Clone, Debug)]
pub struct ContinentScriptReference {
    pub continent: String,
    pub kind: ContinentReferenceKind,
    /// Index of the file in the slice given to [`collect_continent_references`].
    pub file: usize,
    pub node: Span,
    pub location: SourceLocation,
}

struct ContinentContext<'c> {
    file: usize,
    keys: &'c HashSet<String>,
    ai_areas: bool,
    portraits: bool,
    out: &'c mut Vec<ContinentScriptReference>,
}

fn add_continent(script: &Script<'_>, ctx: &mut ContinentContext<'_>, node: &reader::Scalar<'_>, kind: ContinentReferenceKind) {
    if ctx.keys.contains(&*node.value) {
        ctx.out.push(ContinentScriptReference {
            continent: node.value.to_string(),
            kind,
            file: ctx.file,
            node: Span { start: node.start as usize, end: node.end as usize },
            location: script.location(node.start, node.end, None),
        });
    }
}

fn visit_continent_block(script: &Script<'_>, ctx: &mut ContinentContext<'_>, block: &Block<'_>) {
    for entry in &block.entries {
        visit_continent_entry(script, ctx, entry);
    }
}

fn visit_continent_entry(script: &Script<'_>, ctx: &mut ContinentContext<'_>, entry: &Entry<'_>) {
    let assignment = match entry {
        Entry::Block(block) => return visit_continent_block(script, ctx, block),
        Entry::Scalar(_) => return,
        Entry::Assignment(assignment) => assignment,
    };
    let key: &str = &assignment.key.value;
    let block = match &assignment.value {
        Node::Scalar(value) => {
            if key == "is_on_continent" {
                add_continent(script, ctx, value, ContinentReferenceKind::IsOnContinent);
            } else if key == "continent" {
                add_continent(script, ctx, value, ContinentReferenceKind::Continent);
            }
            return;
        }
        Node::Block(block) => block,
    };
    if ctx.ai_areas && key == "continents" {
        for item in &block.entries {
            if let Entry::Scalar(scalar) = item {
                add_continent(script, ctx, scalar, ContinentReferenceKind::AiArea);
            }
        }
    }
    if ctx.portraits && key == "continent" {
        for child in &block.entries {
            if let Entry::Assignment(child) = child
                && child.key.value == "name"
                && let Node::Scalar(value) = &child.value
            {
                add_continent(script, ctx, value, ContinentReferenceKind::Portrait);
            }
        }
    }
    visit_continent_block(script, ctx, block);
}

/// `collectContinentReferences`: every place an active script names one of `keys` as a
/// continent, in load order.
pub fn collect_continent_references<F: Borrow<ScannedFile>>(files: &[F], keys: &HashSet<String>) -> Vec<ContinentScriptReference> {
    let mut references = Vec::new();
    if keys.is_empty() {
        return references;
    }
    for index in active_files(files, &continent_script_file) {
        let file: &ScannedFile = files[index].borrow();
        // A cheap byte check skips the many files that name no continent key at all. The
        // TypeScript compares the latin1 text with the keys; a key with other characters than
        // latin1 can never match it, and the byte comparison is the same for ASCII keys.
        let latin1: String = file.bytes.iter().map(|&b| char::from(b)).collect();
        if !keys.iter().any(|key| latin1.contains(key.as_str())) {
            continue;
        }
        let folder = slashed(&file.relative_path).to_lowercase();
        with_script(&file.bytes, &file.display_path, |script| {
            let mut ctx = ContinentContext {
                file: index,
                keys,
                ai_areas: folder.starts_with("common/ai_areas/"),
                portraits: folder.starts_with("portraits/"),
                out: &mut references,
            };
            visit_continent_block(script, &mut ctx, script.root());
        });
    }
    references
}

/// `droppedContinentDiagnostics`: one warning for each script reference to a continent the new
/// `continent.txt` leaves out.
pub fn dropped_continent_diagnostics<F: Borrow<ScannedFile>>(files: &[F], references: &[ContinentScriptReference]) -> Vec<Diagnostic> {
    references
        .iter()
        .map(|reference| {
            let file: &ScannedFile = files[reference.file].borrow();
            diagnostic(
                "MAP_CONTINENT_DROPPED_REFERENCED",
                Severity::Warning,
                Category::Map,
                format!(
                    "{} names the dropped continent {} ({}); the new continent.txt no longer declares it",
                    file.relative_path,
                    reference.continent,
                    reference.kind.form()
                ),
                Some(reference.location.clone()),
                Some(json!({
                    "continent": reference.continent,
                    "kind": reference.kind.as_str(),
                    "layer": root_kind_name(file.root_kind),
                })),
            )
        })
        .collect()
}

/// The JSON of an unchanged-reference list entry with its entity, as `MAP_REFERENCE_NEEDS_REVIEW`
/// carries it in `details` (`{ ...item, entity }`).
pub fn unchanged_details(item: &UnchangedReference, entity: MapReferenceEntity) -> Value {
    json!({
        "relativePath": item.relative_path,
        "line": item.line,
        "key": item.key,
        "id": item.id,
        "entity": entity.as_str(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoi4_core::canonical::sha256_hex;

    fn scanned(relative: &str, content: &str, root_kind: RootKind, load_order: u32) -> ScannedFile {
        let bytes = content.as_bytes().to_vec();
        let prefix = match root_kind {
            RootKind::Mod => "mod",
            RootKind::Game => "game",
            _ => "fixture",
        };
        ScannedFile {
            absolute_path: format!("C:/fixture/{relative}"),
            display_path: format!("{prefix}:{relative}"),
            relative_path: relative.to_string(),
            root_kind,
            load_order,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: sha256_hex(&bytes),
            bytes,
            shadowed_by: None,
        }
    }

    fn mod_file(relative: &str, content: &str) -> ScannedFile {
        scanned(relative, content, RootKind::Mod, 1)
    }

    const EVENTS: &str = "add_namespace = refs\ncountry_event = {\n\tid = refs.1\n\toption = {\n\t\tname = refs.1.a\n\t\t2 = { add_core_of = ROOT }\n\t\ttransfer_state = 2\n\t\trandom_list = { 50 = { add_political_power = 1 } }\n\t\tadd_state_claim = 7\n\t}\n}\n";

    /// A plain `applyReplacements`: sorted, spliced into the decoded text, written as UTF-8.
    fn apply(document: &RemapDocument<'_>, replacements: &[ReplacementLike]) -> Result<Vec<u8>, MapError> {
        let mut ordered: Vec<&ReplacementLike> = replacements.iter().collect();
        ordered.sort_by_key(|r| (r.start, r.end));
        let mut cursor = 0;
        let mut out = String::new();
        for replacement in ordered {
            if replacement.start < cursor || replacement.end < replacement.start || replacement.end > document.text.len() {
                return Err(MapError::plain("SOURCE_REPLACEMENT_OVERLAP", "Replacement ranges overlap or are invalid"));
            }
            out.push_str(&document.text[cursor..replacement.start]);
            out.push_str(&replacement.text);
            cursor = replacement.end;
        }
        out.push_str(&document.text[cursor..]);
        Ok(out.into_bytes())
    }

    fn request(entity: MapReferenceEntity, mapping: Vec<(i64, Option<Vec<i64>>)>, read_only: ReadOnlySources) -> ReferenceRemapRequest {
        ReferenceRemapRequest {
            entity,
            mapping: mapping.into_iter().map(|(from, to)| RemapEntry { from, to }).collect(),
            read_only_sources: read_only,
            path_prefixes: Vec::new(),
        }
    }

    fn remap(files: &[ScannedFile], request: &ReferenceRemapRequest) -> Result<ReferenceRemapPlan, MapError> {
        plan_reference_remap(files, request, &mut |document, replacements| apply(document, replacements))
    }

    fn text_of(plan: &ReferenceRemapPlan, relative: &str) -> String {
        let file = plan.files.iter().find(|f| f.relative_path == relative).unwrap();
        String::from_utf8(file.content.clone()).unwrap()
    }

    fn exists_in(states: &[i64], provinces: &[i64], regions: &[i64]) -> impl Fn(MapReferenceEntity, i64) -> bool {
        let (states, provinces, regions) = (states.to_vec(), provinces.to_vec(), regions.to_vec());
        move |entity, id| match entity {
            MapReferenceEntity::State => states.contains(&id),
            MapReferenceEntity::Province => provinces.contains(&id),
            MapReferenceEntity::StrategicRegion => regions.contains(&id),
        }
    }

    #[test]
    fn finds_references_by_field_scope_and_folder_and_reports_the_missing_ones() {
        let files = [mod_file("events/refs.txt", EVENTS)];
        let collected = collect_map_script_references(&files, None);
        let seen: Vec<_> = collected.references.iter().map(|r| (r.entity.as_str(), r.id, r.form.as_str(), r.key.as_str())).collect();
        assert_eq!(seen, [("state", 2, "scope", "2"), ("state", 2, "field", "transfer_state"), ("state", 7, "field", "add_state_claim")]);
        let exists = exists_in(&[1, 2], &[1, 2, 3, 4], &[1]);
        let missing = missing_map_reference_diagnostics(&files, &collected.references, &exists);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].code, "MAP_SCRIPT_REFERENCE_MISSING");
        assert_eq!(missing[0].severity, Severity::Error);
        assert_eq!(missing[0].details.as_ref().unwrap()["id"], 7);
        assert_eq!(missing[0].location.as_ref().unwrap().start.line, 9);
    }

    #[test]
    fn reads_a_province_in_prioritize_and_the_state_zero_sentinel_as_what_they_are() {
        // From vanilla `common/decisions/AST.txt` (`prioritize = { 521 7564 }`, a state and a port
        // province) and a total conversion mod's scripted triggers (`NOT = { state = 0 }`).
        let sentinels = "refs_effect = {\n\trandom_owned_state = { prioritize = { 1 4 } add_manpower = 1 }\n\trandom_owned_state = { prioritize = { 9 } add_manpower = 1 }\n\tif = { limit = { NOT = { state = 0 } } add_manpower = 1 }\n\tif = { limit = { state = 9 } add_manpower = 1 }\n}\n";
        let files = [mod_file("common/scripted_effects/refs.txt", sentinels)];
        let collected = collect_map_script_references(&files, None);
        let seen: Vec<_> = collected.references.iter().map(|r| (r.entity.as_str(), r.id, r.key.as_str())).collect();
        assert_eq!(seen, [("state", 1, "prioritize"), ("state", 4, "prioritize"), ("state", 9, "prioritize"), ("state", 9, "state")]);
        let exists = exists_in(&[1, 2], &[1, 2, 3, 4], &[1]);
        let missing = missing_map_reference_diagnostics(&files, &collected.references, &exists);
        let shape: Vec<_> = missing
            .iter()
            .map(|d| (d.code.as_str(), d.severity, d.details.as_ref().unwrap()["id"].clone(), d.details.as_ref().unwrap()["key"].clone()))
            .collect();
        assert_eq!(
            shape,
            [
                ("MAP_SCRIPT_PRIORITIZE_PROVINCE", Severity::Warning, json!(4), json!("prioritize")),
                ("MAP_SCRIPT_REFERENCE_MISSING", Severity::Error, json!(9), json!("prioritize")),
                ("MAP_SCRIPT_REFERENCE_MISSING", Severity::Error, json!(9), json!("state")),
            ]
        );
        // The province in prioritize is its own finding, not a missing reference.
        let (has_state, has_definition, has_region) = (|id: i64| [1, 2].contains(&id), |id: i64| [1, 2, 3, 4].contains(&id), |id: i64| id == 1);
        let owner = |_: i64| None;
        let consistency = map_script_consistency_of(&ConsistencyView {
            source_files: &files,
            states: Vec::new(),
            has_state: &has_state,
            state_owner: &owner,
            has_definition: &has_definition,
            has_region: &has_region,
        });
        assert_eq!((consistency.references, consistency.missing), (4, 2));
    }

    #[test]
    fn a_game_file_is_a_warning_and_a_game_province_in_prioritize_is_information() {
        let files = [scanned("common/decisions/AST.txt", "x = { random_owned_state = { prioritize = { 521 7564 } } }\n", RootKind::Game, 0)];
        let collected = collect_map_script_references(&files, None);
        let exists = exists_in(&[521], &[7564], &[]);
        let diagnostics = missing_map_reference_diagnostics(&files, &collected.references, &exists);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!((diagnostics[0].code.as_str(), diagnostics[0].severity), ("MAP_SCRIPT_PRIORITIZE_PROVINCE", Severity::Info));
        assert_eq!(diagnostics[0].details.as_ref().unwrap()["layer"], "game");
        let none = exists_in(&[], &[], &[]);
        let missing = missing_map_reference_diagnostics(&files, &collected.references, &none);
        assert!(missing.iter().all(|d| d.code == "MAP_SCRIPT_REFERENCE_MISSING" && d.severity == Severity::Warning));
    }

    const GEOGRAPHY: &str = "add_namespace = geo\ncountry_event = {\n\tid = geo.1\n\tis_triggered_only = yes\n\ttrigger = {\n\t\thas_full_control_of_state = 2\n\t\tcapital = 2\n\t}\n\timmediate = {\n\t\trandom_state = { prioritize = { 1 2 } limit = { always = yes } }\n\t\tset_state_controller = 2\n\t\tadd_province_modifier = { static_modifiers = { m } province = { id = 4 id = 5 } }\n\t\t2 = { add_core_of = ROOT }\n\t}\n\toption = { name = geo.1.a }\n}\n";

    #[test]
    fn finds_the_state_and_province_references_scripts_make_through_the_commands_vanilla_uses() {
        let files = [mod_file("events/geography.txt", GEOGRAPHY), mod_file("history/countries/AAA - Aster.txt", "capital = 1\n")];
        let collected = collect_map_script_references(&files, None);
        let mut seen: Vec<String> = collected.references.iter().map(|r| format!("{}:{}:{}", r.entity.as_str(), r.id, r.key)).collect();
        seen.sort();
        let mut expected: Vec<String> = [
            "state:2:has_full_control_of_state",
            "state:2:capital",
            "state:1:prioritize",
            "state:2:prioritize",
            "state:2:set_state_controller",
            "province:4:province.id",
            "province:5:province.id",
            "state:2:2",
            "state:1:capital",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        expected.sort();
        assert_eq!(seen, expected);
    }

    #[test]
    fn merging_state_2_into_1_remaps_every_reference_to_the_survivor() {
        let files = [mod_file("events/geography.txt", GEOGRAPHY)];
        let plan = remap(&files, &request(MapReferenceEntity::State, vec![(2, Some(vec![1]))], ReadOnlySources::Refuse)).unwrap();
        let events = text_of(&plan, "events/geography.txt");
        assert!(events.contains("has_full_control_of_state = 1"));
        assert!(events.contains("capital = 1"));
        assert!(events.contains("prioritize = { 1 1 }"));
        assert!(events.contains("set_state_controller = 1"));
        assert!(events.contains("1 = { add_core_of = ROOT }"));
        assert!(!events.contains("= 2"));
        assert_eq!((plan.rewritten, plan.duplicated, plan.removed), (5, 0, 0));
        assert!(plan.unchanged.is_empty());
        // Nothing the scripts name is left undefined.
        let after = [mod_file("events/geography.txt", &events)];
        let collected = collect_map_script_references(&after, None);
        let exists = exists_in(&[1], &[1, 2, 4, 5], &[]);
        assert!(missing_map_reference_diagnostics(&after, &collected.references, &exists).is_empty());
    }

    #[test]
    fn splitting_state_1_extends_a_list_and_leaves_single_valued_keys_for_review() {
        let files = [mod_file("events/geography.txt", GEOGRAPHY), mod_file("history/countries/AAA - Aster.txt", "capital = 1\n")];
        let plan = remap(&files, &request(MapReferenceEntity::State, vec![(1, Some(vec![1, 9]))], ReadOnlySources::Refuse)).unwrap();
        let events = text_of(&plan, "events/geography.txt");
        assert!(events.contains("prioritize = { 1 9 2 }"));
        assert_eq!(plan.duplicated, 1);
        assert!(text_of(&plan, "history/countries/AAA - Aster.txt").contains("capital = 1"));
        assert_eq!(
            plan.unchanged,
            [UnchangedReference { relative_path: "history/countries/AAA - Aster.txt".into(), line: 1, key: "capital".into(), id: 1 }]
        );
    }

    #[test]
    fn copies_a_reference_for_each_successor_state_and_removes_references_to_removed_ones() {
        let files = [mod_file("events/refs.txt", EVENTS)];
        let plan = remap(&files, &request(MapReferenceEntity::State, vec![(2, Some(vec![2, 5])), (7, None)], ReadOnlySources::Refuse)).unwrap();
        let rewritten = text_of(&plan, "events/refs.txt");
        assert!(rewritten.contains("\t\t2 = { add_core_of = ROOT }\n\t\t5 = { add_core_of = ROOT }"));
        assert!(rewritten.contains("\t\ttransfer_state = 2\n\t\ttransfer_state = 5"));
        assert!(!rewritten.contains("add_state_claim"));
        // Weights in a random_list are not states.
        assert!(rewritten.contains("random_list = { 50 = {"));
        assert_eq!((plan.rewritten, plan.duplicated, plan.removed), (2, 2, 1));
    }

    #[test]
    fn copies_keep_the_files_newline_style() {
        let crlf = EVENTS.replace('\n', "\r\n");
        let files = [mod_file("events/refs.txt", &crlf)];
        let plan = remap(&files, &request(MapReferenceEntity::State, vec![(2, Some(vec![2, 5]))], ReadOnlySources::Refuse)).unwrap();
        assert!(text_of(&plan, "events/refs.txt").contains("\t\t2 = { add_core_of = ROOT }\r\n\t\t5 = { add_core_of = ROOT }"));
    }

    #[test]
    fn refuses_to_edit_game_files_unless_told_to_override_them_in_the_mod() {
        let files = [scanned("events/vanilla.txt", EVENTS, RootKind::Game, 0)];
        let refused = remap(&files, &request(MapReferenceEntity::State, vec![(2, Some(vec![5]))], ReadOnlySources::Refuse)).unwrap_err();
        assert_eq!(refused.code, "MAP_EXTERNAL_REFERENCE_READ_ONLY");
        assert_eq!(refused.details["total"], 1);
        let overridden = remap(&files, &request(MapReferenceEntity::State, vec![(2, Some(vec![5]))], ReadOnlySources::Override)).unwrap();
        assert!(text_of(&overridden, "events/vanilla.txt").contains("5 = { add_core_of = ROOT }"));
        assert!(overridden.files[0].overrides_read_only);
    }

    #[test]
    fn refuses_nested_multi_target_references_and_unparsable_scripts() {
        let nested = "x = {\n\t1 = {\n\t\t2 = { add_core_of = ROOT }\n\t}\n}\n";
        let files = [mod_file("events/nested.txt", nested)];
        let error = remap(&files, &request(MapReferenceEntity::State, vec![(1, Some(vec![1, 5])), (2, Some(vec![2, 6]))], ReadOnlySources::Refuse)).unwrap_err();
        assert_eq!(error.code, "MAP_REFERENCE_REMAP_NESTED");
        let broken = [mod_file("events/broken.txt", "country_event = { id = broken.1 option = {\n\ttransfer_state = 2\n")];
        let error = remap(&broken, &request(MapReferenceEntity::State, vec![(2, Some(vec![3]))], ReadOnlySources::Refuse)).unwrap_err();
        assert_eq!(error.code, "MAP_EXTERNAL_SCRIPT_PARSE_BLOCKED");
        assert_eq!(error.details["files"], json!(["events/broken.txt"]));
        // A file that does not mention a mapped number is never read, so its errors do not matter.
        let unrelated = [mod_file("events/broken.txt", "country_event = { id = broken.1 option = {\n")];
        assert!(remap(&unrelated, &request(MapReferenceEntity::State, vec![(2, Some(vec![3]))], ReadOnlySources::Refuse)).unwrap().files.is_empty());
    }

    #[test]
    fn matches_mapped_numbers_as_whole_tokens_only() {
        let keys = vec!["2".to_string(), "-3".to_string()];
        assert!(mentions_mapped_number(b"a = 2\n", &keys));
        assert!(mentions_mapped_number(b"{2}", &keys));
        assert!(mentions_mapped_number(b"a = -3 ", &keys));
        assert!(!mentions_mapped_number(b"a = 22 b = 2.5 c = x2 d = 2x", &keys));
        assert!(!mentions_mapped_number(b"a = 3", &keys));
    }

    #[test]
    fn path_prefixes_limit_a_remap_to_a_folder() {
        let files = [mod_file("events/a.txt", "transfer_state = 2\n"), mod_file("common/decisions/b.txt", "transfer_state = 2\n")];
        let mut limited = request(MapReferenceEntity::State, vec![(2, Some(vec![3]))], ReadOnlySources::Refuse);
        limited.path_prefixes = vec!["Events\\".to_string()];
        let plan = remap(&files, &limited).unwrap();
        assert_eq!(plan.files.iter().map(|f| f.relative_path.as_str()).collect::<Vec<_>>(), ["events/a.txt"]);
    }

    #[test]
    fn knows_the_script_folders() {
        for yes in ["events/a.txt", "events\\sub\\A.TXT", "common/national_focus/x/y.txt", "history/units/AAA.txt", "COMMON/Ai_Areas/default.txt"] {
            assert!(map_reference_script_file(yes), "{yes}");
        }
        for no in ["events/.txt", "events/a.yml", "common/country_tags/x.txt", "common/scripted_guis/a.txt", "map/events/a.txt", "events/a\nb.txt"] {
            assert!(!map_reference_script_file(no), "{no}");
        }
        assert!(country_tag_file("common/country_tags/00_tags.txt"));
        assert!(!country_tag_file("common/country_tags/sub/00_tags.txt"));
    }

    #[test]
    fn checks_tags_and_capitals_against_the_declared_tags() {
        let tags = mod_file("common/country_tags/00_tags.txt", "AAA = \"countries/Aster.txt\"\nBBB = \"countries/Bell.txt\"\n");
        let capital = mod_file("history/countries/BBB - Bell.txt", "capital = 1\n");
        let files = [tags, capital];
        let expected: HashSet<String> = ["AAA", "BBB"].iter().map(|s| s.to_string()).collect();
        assert_eq!(declared_country_tags(&files), Some(expected));
        assert_eq!(declared_country_tags::<ScannedFile>(&[]), None);
        let cores = vec!["AAA".to_string(), "ZZZ".to_string()];
        let claims: Vec<String> = Vec::new();
        let states = vec![
            ConsistencyState { id: 1, owner: Some("AAA"), controller: None, cores: &cores, claims: &claims, path: "mod:history/states/1.txt" },
            ConsistencyState { id: 2, owner: Some("BBB"), controller: None, cores: &claims, claims: &claims, path: "mod:history/states/2.txt" },
        ];
        let (has_state, has_definition, has_region) = (|id: i64| id == 1 || id == 2, |_: i64| true, |_: i64| true);
        let owner = |id: i64| Some(if id == 1 { "AAA" } else { "BBB" }.to_string());
        let result = map_script_consistency_of(&ConsistencyView {
            source_files: &files,
            states,
            has_state: &has_state,
            state_owner: &owner,
            has_definition: &has_definition,
            has_region: &has_region,
        });
        let codes: Vec<_> = result.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(codes, ["MAP_STATE_TAG_UNKNOWN", "MAP_COUNTRY_CAPITAL_NOT_OWNED"]);
        assert_eq!(result.diagnostics[0].details.as_ref().unwrap()["tag"], "ZZZ");
        assert_eq!(result.diagnostics[0].location.as_ref().unwrap().path, "mod:history/states/1.txt");
        assert_eq!(result.diagnostics[1].details.as_ref().unwrap()["owner"], "AAA");
        assert_eq!((result.references, result.missing), (1, 0));
    }

    #[test]
    fn a_capital_in_a_state_the_country_does_not_start_with_is_not_flagged() {
        let tags = mod_file("common/country_tags/00_tags.txt", "AAA = \"x\"\nBBB = \"y\"\n");
        let capital = mod_file("history/countries/BBB - Bell.txt", "capital = 1\n");
        let files = [tags, capital];
        let states = vec![ConsistencyState { id: 1, owner: Some("AAA"), controller: None, cores: &[], claims: &[], path: "mod:history/states/1.txt" }];
        let (has_state, has_definition, has_region) = (|_: i64| true, |_: i64| true, |_: i64| true);
        let owner = |_: i64| Some("AAA".to_string());
        let result = map_script_consistency_of(&ConsistencyView {
            source_files: &files,
            states,
            has_state: &has_state,
            state_owner: &owner,
            has_definition: &has_definition,
            has_region: &has_region,
        });
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn warns_about_each_script_reference_to_a_dropped_continent_by_file_and_line() {
        let files = vec![
            scanned("common/scripted_triggers/probe_triggers.txt", "probe_in_europe = {\n\tcapital_scope = { is_on_continent = europe }\n}\n", RootKind::Game, 0),
            scanned("common/ai_areas/default.txt", "areas = {\n\tafrica = {\n\t\tcontinents = { africa }\n\t}\n}\n", RootKind::Game, 0),
            scanned("portraits/00_portraits.txt", "continent = {\n\tname = europe\n\tarmy = { male = { } }\n}\n", RootKind::Game, 0),
            mod_file(
                "events/probe.txt",
                "country_event = {\n\tid = probe.1\n\ttrigger = {\n\t\tany_state_in = { continent = africa }\n\t\tcapital_scope = { is_on_continent = world_continent_1 }\n\t}\n\tai_chance = { area = europe }\n}\n",
            ),
            scanned("common/ideas/unrelated.txt", "ideas = { x = { cost = 1 } }\n", RootKind::Game, 0),
        ];
        let keys: HashSet<String> = ["africa", "europe"].iter().map(|s| s.to_string()).collect();
        let references = collect_continent_references(&files, &keys);
        let diagnostics = dropped_continent_diagnostics(&files, &references);
        let mut shape: Vec<_> = diagnostics
            .iter()
            .map(|d| {
                let details = d.details.as_ref().unwrap();
                (
                    d.severity,
                    d.location.as_ref().unwrap().path.clone(),
                    d.location.as_ref().unwrap().start.line,
                    details["continent"].as_str().unwrap().to_string(),
                    details["kind"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        shape.sort_by(|a, b| a.1.cmp(&b.1));
        let expected = [
            ("game:common/ai_areas/default.txt", 3, "africa", "ai_area"),
            ("game:common/scripted_triggers/probe_triggers.txt", 2, "europe", "is_on_continent"),
            ("game:portraits/00_portraits.txt", 2, "europe", "portrait"),
            ("mod:events/probe.txt", 4, "africa", "continent"),
        ];
        assert_eq!(shape.len(), expected.len());
        for (got, want) in shape.iter().zip(expected) {
            assert_eq!((got.0, got.1.as_str(), got.2, got.3.as_str(), got.4.as_str()), (Severity::Warning, want.0, want.1, want.2, want.3));
        }
        // The `area = europe` of the AI chance is no continent reference.
        assert!(collect_continent_references(&files, &HashSet::new()).is_empty());
    }

    #[test]
    fn shadowed_files_are_not_read() {
        let mut shadowed = mod_file("events/refs.txt", EVENTS);
        shadowed.shadowed_by = Some("mod:events/refs.txt".into());
        assert!(collect_map_script_references(&[shadowed], None).references.is_empty());
    }

    #[test]
    fn indent_before_reads_the_line_prefix() {
        let text = "a\n\t\tb = 1\n";
        assert_eq!(indent_before(text, 4), "\t\t");
        assert_eq!(indent_before(text, 0), "");
        assert_eq!(indent_before("  x", 2), "  ");
    }
}
