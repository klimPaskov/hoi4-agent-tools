//! The edits behind `hoi4.country_write` (packet T1): add, update or remove one country across
//! its files, one file per call. The caller names the file (`target`) and passes the same input to
//! each call, so one tool call becomes one plan per file and one journaled transaction.
//!
//! New in the parallel port; the text of new files is ported from `create_world` (see
//! `generate.rs`). The edits use this crate's source helpers only: every byte outside the touched
//! values and blocks, the comments, the order, unknown fields, the newline style and the encoding
//! come back as they were read, and a layout the edit cannot place safely is refused with the
//! reason.

pub mod generate;

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::history::{set_top_level_scalar, top_level_insertion};
use crate::idea::remove_edit;
use crate::source::{
    Block, Decoded, Entry, Item, Replacement, Source, Value, WriteResult, apply_replacements, assignments, blank, block_of, fail, line_indent, line_start,
    scalar_of,
};
use generate::{
    BookmarkCountry, BookmarkFile, GraphicalCulture, HistorySpec, Rgb, block_text, bookmark_country_block, bookmark_file, colors_entry, country_file,
    history_file, number, politics_lines, popularity_lines, rgb_block, tag_line, technology_lines,
};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Operation {
    Add,
    Update,
    Remove,
}

impl Operation {
    pub fn name(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Update => "update",
            Self::Remove => "remove",
        }
    }
}

/// The file of the country a call edits.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// A `common/country_tags/*.txt` file.
    Tags,
    /// The country's `common/countries/<file>.txt`.
    Country,
    /// `common/countries/colors.txt`.
    Colors,
    /// The country's `history/countries/<TAG> - <name>.txt`.
    History,
    /// A `common/bookmarks/*.txt` file.
    Bookmark,
}

impl Target {
    pub fn name(self) -> &'static str {
        match self {
            Self::Tags => "tags",
            Self::Country => "country",
            Self::Colors => "colors",
            Self::History => "history",
            Self::Bookmark => "bookmark",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Major,
    Minor,
}

/// A new bookmark file.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NewBookmark {
    pub desc: String,
    pub date: String,
    pub picture: String,
    #[serde(default)]
    pub default: bool,
    pub other_history: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkSpec {
    /// The bookmark's `name` (its localisation key). Remove may leave it out to clear every
    /// bookmark of the file.
    pub name: Option<String>,
    pub ideology: Option<String>,
    pub history: Option<String>,
    pub role: Option<Role>,
    pub create: Option<NewBookmark>,
}

/// What the game defines, for the checks: the caller collects it from the active sources.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Known {
    /// Every tag of an active tag file, dynamic ones included.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Names a tag must not take because the game reads them as script (documented effects and
    /// triggers of three characters, upper-cased).
    #[serde(default)]
    pub reserved_names: Vec<String>,
    /// State ids; empty skips the capital check.
    #[serde(default)]
    pub states: Vec<u32>,
    /// Graphical cultures; empty skips the culture check.
    #[serde(default)]
    pub cultures: Vec<String>,
    /// Ideologies; empty skips the ideology check.
    #[serde(default)]
    pub ideologies: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CountryWriteInput {
    pub operation: Operation,
    pub target: Target,
    pub tag: String,
    /// The country file's path under `common/`, `countries/<TAG> - <name>.txt`, for the tag line.
    pub country_file: Option<String>,
    pub graphical_culture: Option<GraphicalCulture>,
    pub color: Option<Rgb>,
    pub color_ui: Option<Rgb>,
    pub history: Option<HistorySpec>,
    pub bookmark: Option<BookmarkSpec>,
    #[serde(default)]
    pub known: Known,
}

#[derive(Debug)]
pub struct CountryWritePlan {
    pub operation: Operation,
    pub target: Target,
    pub tag: String,
    pub path: String,
    /// `create`, `modify`, `delete` or `unchanged`.
    pub action: &'static str,
    pub edits: Vec<Replacement>,
    /// The file after the edit; empty when the file is deleted.
    pub bytes: Vec<u8>,
}

impl CountryWritePlan {
    pub fn to_json(&self) -> Json {
        json!({
            "operation": self.operation.name(),
            "target": self.target.name(),
            "tag": self.tag,
            "path": self.path,
            "action": self.action,
            "edits": self.edits.iter().map(Replacement::to_json).collect::<Vec<_>>(),
        })
    }
}

/// The Windows device names a flag file cannot take.
const DEVICE_NAMES: [&str; 4] = ["AUX", "CON", "NUL", "PRN"];

/// A tag a new country may take: an upper-case letter and two upper-case letters or digits.
pub fn new_tag_is_valid(tag: &str) -> bool {
    let b = tag.as_bytes();
    b.len() == 3 && b[0].is_ascii_uppercase() && b[1..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// A tag an existing country may have: three upper-case letters or digits.
fn existing_tag_is_valid(tag: &str) -> bool {
    tag.len() == 3 && tag.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// The dynamic country names `D00` to `D99`.
fn is_dynamic_name(tag: &str) -> bool {
    let b = tag.as_bytes();
    b.len() == 3 && b[0] == b'D' && b[1].is_ascii_digit() && b[2].is_ascii_digit()
}

/// The reserved names a refusal lists: the dynamic range, the device names and the script names.
pub fn reserved_tags(known: &Known) -> Json {
    let documented = reserved_names(known);
    json!({ "dynamic": "D00-D99", "deviceNames": DEVICE_NAMES, "scriptNames": documented })
}

/// The documented script names a tag must not take, upper-cased and sorted.
fn reserved_names(known: &Known) -> Vec<String> {
    let mut documented: Vec<String> = known.reserved_names.iter().map(|n| n.to_ascii_uppercase()).filter(|n| existing_tag_is_valid(n)).collect();
    documented.sort();
    documented.dedup();
    documented
}

/// A list for a refusal message: background jobs keep only the code and the message of a
/// refusal, so what it lists must be in the message too. At most 20 names, then a count.
pub fn listed<S: AsRef<str>>(names: &[S]) -> String {
    let shown: Vec<&str> = names.iter().take(20).map(AsRef::as_ref).collect();
    let more = names.len().saturating_sub(shown.len());
    if shown.is_empty() {
        "none".to_string()
    } else if more > 0 {
        format!("{} and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

fn token_is_valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b':' | b'@'))
}

fn quoted_is_valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.contains(['"', '\r', '\n'])
}

fn date_is_valid(value: &str, parts: &[usize]) -> bool {
    let split: Vec<&str> = value.split('.').collect();
    parts.contains(&split.len()) && split.iter().all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn invalid<T>(field: &str, value: impl Into<String>, why: &str) -> WriteResult<T> {
    let value = value.into();
    fail("COUNTRY_WRITE_VALUE_INVALID", format!("{field} {} {why}", json!(value)), json!({ "field": field, "value": value }))
}

fn required<T>(field: &str, why: &str) -> WriteResult<T> {
    fail("COUNTRY_WRITE_FIELD_REQUIRED", format!("{field} is required {why}"), json!({ "field": field }))
}

fn check_ideology(field: &str, ideology: &str, known: &Known) -> WriteResult<()> {
    if !token_is_valid(ideology) {
        return invalid(field, ideology, "is not an ideology name");
    }
    if !known.ideologies.is_empty() && !known.ideologies.iter().any(|i| i == ideology) {
        return fail(
            "COUNTRY_WRITE_IDEOLOGY_UNKNOWN",
            format!("{ideology} is not an ideology of the active common/ideologies files; they define {}", listed(&known.ideologies)),
            json!({ "field": field, "ideology": ideology, "known": known.ideologies }),
        );
    }
    Ok(())
}

/// The checks that need no file: the tag, the values and what the game defines.
pub fn check_input(input: &CountryWriteInput) -> WriteResult<()> {
    let known = &input.known;
    let tag = input.tag.as_str();
    if input.operation == Operation::Add {
        if !new_tag_is_valid(tag) {
            return fail(
                "COUNTRY_WRITE_TAG_INVALID",
                format!("{} is not a new country tag; a tag is an upper-case letter and two upper-case letters or digits", json!(tag)),
                json!({ "tag": tag, "pattern": "^[A-Z][A-Z0-9]{2}$" }),
            );
        }
        if is_dynamic_name(tag) || DEVICE_NAMES.contains(&tag) || known.reserved_names.iter().any(|n| n.eq_ignore_ascii_case(tag)) {
            return fail(
                "COUNTRY_WRITE_TAG_RESERVED",
                format!(
                    "{tag} is reserved: the game or the file system reads it as something else. Reserved: D00-D99, {}, {}",
                    DEVICE_NAMES.join(", "),
                    listed(&reserved_names(known))
                ),
                json!({ "tag": tag, "reserved": reserved_tags(known) }),
            );
        }
        if known.tags.iter().any(|t| t == tag) {
            return fail("COUNTRY_WRITE_TAG_EXISTS", format!("{tag} is already a country tag"), json!({ "tag": tag }));
        }
    } else if !existing_tag_is_valid(tag) {
        return fail("COUNTRY_WRITE_TAG_INVALID", format!("{} is not a country tag", json!(tag)), json!({ "tag": tag, "pattern": "^[A-Z0-9]{3}$" }));
    }
    if let Some(file) = &input.country_file
        && (!file.starts_with("countries/") || !file.ends_with(".txt") || !quoted_is_valid(file) || file.contains(".."))
    {
        invalid("countryFile", file.as_str(), "is not a .txt path under common/countries")?;
    }
    if let Some(culture) = &input.graphical_culture {
        for (field, value, suffix) in [("graphicalCulture.gfx", &culture.gfx, "_gfx"), ("graphicalCulture.twoD", &culture.two_d, "_2d")] {
            let in_list = known.cultures.is_empty() || known.cultures.iter().any(|c| c == value);
            if !token_is_valid(value) || !value.ends_with(suffix) || !in_list {
                return fail(
                    "COUNTRY_WRITE_CULTURE_UNKNOWN",
                    format!(
                        "{value} is not a {suffix} graphical culture of common/graphicalculturetype.txt; it lists {}",
                        listed(&known.cultures.iter().filter(|c| c.ends_with(suffix)).collect::<Vec<_>>())
                    ),
                    json!({ "field": field, "culture": value, "known": known.cultures.iter().filter(|c| c.ends_with(suffix)).collect::<Vec<_>>() }),
                );
            }
        }
    }
    if let Some(history) = &input.history {
        if let Some(capital) = history.capital
            && !known.states.is_empty()
            && !known.states.contains(&capital)
        {
            return fail(
                "COUNTRY_WRITE_CAPITAL_UNKNOWN",
                format!("State {capital} is not defined in the active history/states files"),
                json!({ "capital": capital }),
            );
        }
        if let Some(oob) = &history.oob
            && !token_is_valid(oob)
        {
            invalid("history.oob", oob.as_str(), "is not an order of battle file name (without .txt)")?;
        }
        for idea in history.ideas.iter().flatten() {
            if !token_is_valid(idea) {
                invalid("history.ideas", idea.as_str(), "is not an idea id")?;
            }
        }
        for (field, value) in [("history.stability", history.stability), ("history.warSupport", history.war_support)] {
            if let Some(value) = value
                && !(0.0..=1.0).contains(&value)
            {
                invalid(field, number(value), "is outside 0 to 1")?;
            }
        }
        for tech in history.technology.iter().flatten() {
            if !token_is_valid(&tech.id) {
                invalid("history.technology", tech.id.as_str(), "is not a technology id")?;
            }
        }
        for character in history.recruit_characters.iter().flatten() {
            if !token_is_valid(character) {
                invalid("history.recruitCharacters", character.as_str(), "is not a character id")?;
            }
        }
        if let Some(politics) = &history.politics {
            check_ideology("history.politics.rulingParty", &politics.ruling_party, known)?;
            if let Some(date) = &politics.last_election
                && !date_is_valid(date, &[3])
            {
                invalid("history.politics.lastElection", date.as_str(), "is not a date such as 1932.1.1")?;
            }
        }
        if let Some(popularities) = &history.popularities {
            let mut seen: Vec<&str> = Vec::new();
            for popularity in popularities {
                check_ideology("history.popularities", &popularity.ideology, known)?;
                if seen.contains(&popularity.ideology.as_str()) {
                    invalid("history.popularities", popularity.ideology.as_str(), "is listed twice")?;
                }
                seen.push(&popularity.ideology);
            }
            let total: u32 = popularities.iter().map(|p| p.value).sum();
            if total != 100 {
                return fail(
                    "COUNTRY_WRITE_POPULARITIES_INVALID",
                    format!("The popularities add up to {total}; the game needs 100"),
                    json!({ "total": total }),
                );
            }
        }
        if let Some(leader) = &history.leader {
            for (field, value) in
                [("history.leader.name", &leader.name), ("history.leader.picture", &leader.picture), ("history.leader.expire", &leader.expire)]
            {
                if !quoted_is_valid(value) {
                    invalid(field, value.as_str(), "cannot be written in quotes")?;
                }
            }
            check_ideology("history.leader.ideology", &leader.ideology, &Known::default())?;
        }
    }
    if let Some(bookmark) = &input.bookmark {
        if let Some(name) = &bookmark.name
            && !quoted_is_valid(name)
        {
            invalid("bookmark.name", name.as_str(), "cannot be written in quotes")?;
        }
        if let Some(history) = &bookmark.history
            && !quoted_is_valid(history)
        {
            invalid("bookmark.history", history.as_str(), "cannot be written in quotes")?;
        }
        if let Some(ideology) = &bookmark.ideology {
            check_ideology("bookmark.ideology", ideology, known)?;
        }
        if let Some(create) = &bookmark.create {
            for (field, value) in [("bookmark.create.desc", &create.desc), ("bookmark.create.picture", &create.picture)] {
                if !quoted_is_valid(value) {
                    invalid(field, value.as_str(), "cannot be written in quotes")?;
                }
            }
            if let Some(other) = &create.other_history
                && !quoted_is_valid(other)
            {
                invalid("bookmark.create.otherHistory", other.as_str(), "cannot be written in quotes")?;
            }
            if !date_is_valid(&create.date, &[3, 4]) {
                invalid("bookmark.create.date", create.date.as_str(), "is not a date such as 1936.1.1.12")?;
            }
        }
    }
    Ok(())
}

/// The fields each target needs to create its file.
fn check_required_for_add(input: &CountryWriteInput) -> WriteResult<()> {
    match input.target {
        Target::Tags if input.country_file.is_none() => required("countryFile", "to add the tag line"),
        Target::Country if input.graphical_culture.is_none() => required("graphicalCulture", "to create the country file"),
        Target::Country | Target::Colors if input.color.is_none() => required("color", "to create the country"),
        Target::History => {
            let history = input.history.as_ref();
            if history.and_then(|h| h.capital).is_none() {
                return required("history.capital", "to create the history file");
            }
            if history.and_then(|h| h.politics.as_ref()).is_none() {
                return required("history.politics", "to create the history file");
            }
            if history.and_then(|h| h.popularities.as_ref()).is_none_or(Vec::is_empty) {
                return required("history.popularities", "to create the history file");
            }
            Ok(())
        }
        Target::Bookmark => {
            let bookmark = input.bookmark.as_ref();
            if bookmark.and_then(|b| b.ideology.as_ref()).is_none() {
                return required("bookmark.ideology", "to list the country in a bookmark");
            }
            if bookmark.is_some_and(|b| b.create.is_none() && b.name.is_none()) {
                return required("bookmark.name", "to find the bookmark");
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// One plan per call: the file `path`, with its bytes, or none when the call creates it.
pub fn plan_country_write(bytes: Option<&[u8]>, path: &str, input: &CountryWriteInput) -> WriteResult<CountryWritePlan> {
    check_input(input)?;
    if input.operation == Operation::Add {
        check_required_for_add(input)?;
    }
    let plan = |action: &'static str, edits: Vec<Replacement>, bytes: Vec<u8>| CountryWritePlan {
        operation: input.operation,
        target: input.target,
        tag: input.tag.clone(),
        path: path.to_string(),
        action,
        edits,
        bytes,
    };
    let Some(bytes) = bytes else {
        let text = new_file(input, path)?;
        let decoded = Decoded::new(text.as_bytes());
        let written = Source::new(&decoded, path);
        if written.has_blocking() {
            return fail(
                "COUNTRY_WRITE_RESULT_INVALID",
                "The new file would have syntax errors",
                json!({ "path": path, "diagnosticCodes": written.diagnostic_codes() }),
            );
        }
        let edit = Replacement { start: 0, end: 0, text: text.clone(), description: format!("create {path} for {}", input.tag) };
        return Ok(plan("create", vec![edit], text.into_bytes()));
    };
    let decoded = Decoded::new(bytes);
    let source = Source::new(&decoded, path);
    if source.has_blocking() {
        return fail(
            "COUNTRY_WRITE_SOURCE_INVALID",
            "The source has syntax errors and cannot be edited safely",
            json!({ "path": path, "diagnosticCodes": source.diagnostic_codes() }),
        );
    }
    let whole_file = matches!(input.target, Target::Country | Target::History);
    if whole_file && input.operation == Operation::Add {
        return fail("COUNTRY_WRITE_FILE_EXISTS", format!("{path} already exists, so add cannot create it"), json!({ "path": path }));
    }
    if whole_file && input.operation == Operation::Remove {
        return Ok(plan("delete", Vec::new(), Vec::new()));
    }
    if input.target == Target::Bookmark && input.bookmark.as_ref().is_some_and(|b| b.create.is_some()) {
        return fail("COUNTRY_WRITE_FILE_EXISTS", format!("{path} already exists; name its bookmark instead of creating one"), json!({ "path": path }));
    }
    let edits = match input.target {
        Target::Tags => tags_edits(&source, input)?,
        Target::Country => country_edits(&source, input)?,
        Target::Colors => colors_edits(&source, input)?,
        Target::History => history_edits(&source, input)?,
        Target::Bookmark => bookmark_edits(&source, input)?,
    };
    if edits.is_empty() {
        return Ok(plan("unchanged", edits, bytes.to_vec()));
    }
    let (after_text, new_bytes) = apply_replacements(&source, &edits)?;
    let written_decoded = Decoded::new(&new_bytes);
    let written = Source::new(&written_decoded, path);
    if written.has_blocking() || written.text() != after_text {
        return fail(
            "COUNTRY_WRITE_RESULT_INVALID",
            "The edit would leave the file with syntax errors",
            json!({ "path": path, "diagnosticCodes": written.diagnostic_codes() }),
        );
    }
    Ok(plan("modify", edits, new_bytes))
}

fn new_file(input: &CountryWriteInput, path: &str) -> WriteResult<String> {
    let not_found = || fail("COUNTRY_WRITE_FILE_NOT_FOUND", format!("{path} does not exist, and only add creates it"), json!({ "path": path }));
    let tag = input.tag.as_str();
    match (input.operation, input.target) {
        (Operation::Add, Target::Tags) => Ok(format!("{}\n", tag_line(tag, input.country_file.as_deref().unwrap_or_default()))),
        (Operation::Add, Target::Country) => Ok(country_file(input.graphical_culture.as_ref().expect("checked"), input.color.expect("checked"))),
        (Operation::Add, Target::Colors) => {
            let color = input.color.expect("checked");
            Ok(format!("{}\n", colors_entry(tag, color, input.color_ui.unwrap_or(color))))
        }
        (Operation::Add, Target::History) => Ok(history_file(input.history.as_ref().expect("checked"))),
        (Operation::Add, Target::Bookmark) => {
            let bookmark = input.bookmark.as_ref().expect("checked");
            let Some(create) = &bookmark.create else {
                return fail(
                    "COUNTRY_WRITE_BOOKMARK_NOT_FOUND",
                    format!("{path} does not exist; give bookmark.create to make a new bookmark there"),
                    json!({ "path": path }),
                );
            };
            let Some(name) = &bookmark.name else {
                return required("bookmark.name", "to create a bookmark");
            };
            Ok(bookmark_file(&BookmarkFile {
                name: name.clone(),
                desc: create.desc.clone(),
                date: create.date.clone(),
                picture: create.picture.clone(),
                default_country: tag.to_string(),
                default: create.default,
                countries: vec![bookmark_country(input)],
                other_history: create.other_history.clone(),
            }))
        }
        _ => not_found(),
    }
}

fn bookmark_country(input: &CountryWriteInput) -> BookmarkCountry {
    let bookmark = input.bookmark.as_ref().expect("checked");
    BookmarkCountry {
        tag: input.tag.clone(),
        history: bookmark.history.clone(),
        ideology: bookmark.ideology.clone().unwrap_or_default(),
        minor: bookmark.role == Some(Role::Minor),
    }
}

/// The edit that appends one line at the end of a file, keeping its last-line state.
fn append_line(source: &Source<'_>, line: &str, description: String) -> Replacement {
    let bytes = source.bytes();
    let newline = source.newline();
    let end = bytes.len();
    let text = if bytes.is_empty() || bytes.ends_with(b"\n") || bytes.ends_with(b"\r") { format!("{line}{newline}") } else { format!("{newline}{line}") };
    Replacement { start: end, end, text, description }
}

/// Every top-level entry whose key is the tag (quotes removed).
fn top_level<'b, 'a>(source: &'b Source<'a>, tag: &str) -> Vec<&'b Entry<'a>> {
    assignments(&source.document.root, Some(tag))
}

fn tags_edits(source: &Source<'_>, input: &CountryWriteInput) -> WriteResult<Vec<Replacement>> {
    let tag = input.tag.as_str();
    let found = top_level(source, tag);
    match input.operation {
        Operation::Add => {
            let dynamic = assignments(&source.document.root, Some("dynamic_tags")).iter().any(|e| scalar_of(e).as_deref() == Some("yes"));
            if dynamic {
                return fail(
                    "COUNTRY_WRITE_TAG_FILE_DYNAMIC",
                    format!("{} holds dynamic tags (dynamic_tags = yes), which the game keeps for countries made at run time", source.path),
                    json!({ "path": source.path }),
                );
            }
            if let Some(first) = found.first() {
                return fail(
                    "COUNTRY_WRITE_TAG_EXISTS",
                    format!("{tag} is already a country tag in {}", source.path),
                    json!({ "tag": tag, "path": source.path, "line": first.key.line }),
                );
            }
            let line = tag_line(tag, input.country_file.as_deref().unwrap_or_default());
            Ok(vec![append_line(source, &line, format!("add {tag}"))])
        }
        Operation::Update => {
            let Some(file) = &input.country_file else { return Ok(Vec::new()) };
            let [entry] = found.as_slice() else {
                return not_found_or_duplicate(source, tag, found.len());
            };
            let Value::Scalar(value) = &entry.value else {
                return fail("COUNTRY_WRITE_LAYOUT_UNSUPPORTED", format!("{tag} in {} is not a tag line", source.path), json!({ "line": entry.key.line }));
            };
            let text = format!("\"{file}\"");
            if source.text()[value.start as usize..value.end as usize] == text {
                return Ok(Vec::new());
            }
            Ok(vec![Replacement { start: value.start as usize, end: value.end as usize, text, description: format!("point {tag} at {file}") }])
        }
        Operation::Remove => {
            if found.is_empty() {
                return not_found_or_duplicate(source, tag, 0);
            }
            Ok(found.iter().map(|entry| remove_edit(source, tag, entry.key.start as usize, entry.end() as usize, true)).collect())
        }
    }
}

fn not_found_or_duplicate<T>(source: &Source<'_>, tag: &str, count: usize) -> WriteResult<T> {
    if count == 0 {
        fail("COUNTRY_WRITE_TAG_NOT_FOUND", format!("{tag} is not in {}", source.path), json!({ "tag": tag, "path": source.path }))
    } else {
        fail(
            "COUNTRY_WRITE_LAYOUT_UNSUPPORTED",
            format!("{tag} appears {count} times in {}, so the edit has no single place", source.path),
            json!({ "tag": tag, "path": source.path, "count": count }),
        )
    }
}

/// The byte range of a value, a colour value taking its `rgb`/`hsv` word and the block after it.
fn value_range(block: &Block<'_>, entry: &Entry<'_>) -> (usize, usize) {
    match &entry.value {
        Value::Block(inner) => (inner.start as usize, inner.end as usize),
        Value::Scalar(scalar) => {
            let at = block.entries.iter().position(|item| matches!(item, Item::Assignment(a) if a.key.start == entry.key.start));
            let next = at.and_then(|i| block.entries.get(i + 1));
            match next {
                Some(Item::Block(colour)) if is_colour_space(&scalar.value) => (scalar.start as usize, colour.end as usize),
                _ => (scalar.start as usize, scalar.end as usize),
            }
        }
    }
}

fn is_colour_space(word: &str) -> bool {
    ["rgb", "hsv", "hsv360"].iter().any(|w| w.eq_ignore_ascii_case(word))
}

/// Sets `key` to the text `value` at the top level of the file: the value replaced in place, or a
/// new line after the last top-level assignment. A key set twice is refused.
fn set_top_level_value(source: &Source<'_>, key: &str, value: &str) -> WriteResult<Vec<Replacement>> {
    let root = &source.document.root;
    let found: Vec<&Entry> = root.assignments().filter(|e| e.key.value.eq_ignore_ascii_case(key)).collect();
    match found.as_slice() {
        [] => {
            let (at, indent, prefix) = top_level_insertion(source);
            let newline = source.newline();
            let text = if prefix { format!("{newline}{indent}{key} = {value}") } else { format!("{key} = {value}{newline}") };
            Ok(vec![Replacement { start: at, end: at, text, description: format!("add {key}") }])
        }
        [entry] => {
            let (start, end) = value_range(root, entry);
            if source.text()[start..end] == *value {
                return Ok(Vec::new());
            }
            Ok(vec![Replacement { start, end, text: value.to_string(), description: format!("set {}", entry.key.value) }])
        }
        many => fail(
            "COUNTRY_WRITE_LAYOUT_UNSUPPORTED",
            format!("{key} is set {} times at the top level of {}, so the edit has no single place", many.len(), source.path),
            json!({ "key": key, "path": source.path, "lines": many.iter().map(|e| e.key.line).collect::<Vec<_>>() }),
        ),
    }
}

/// Sets a top-level block (`set_politics = { ... }`) whole: the block replaced, or added after the
/// last top-level assignment. The block's own indentation unit is the file's, tabs by default.
fn set_top_level_block(source: &Source<'_>, key: &str, lines: &[String]) -> WriteResult<Vec<Replacement>> {
    let newline = source.newline();
    let unit = indent_unit(source, &source.document.root);
    let root = &source.document.root;
    let found: Vec<&Entry> = root.assignments().filter(|e| e.key.value.eq_ignore_ascii_case(key)).collect();
    match found.as_slice() {
        [] => {
            let (at, indent, prefix) = top_level_insertion(source);
            let block = block_text(key, lines, &indent, &unit, newline);
            let text = if prefix { format!("{newline}{indent}{block}") } else { format!("{block}{newline}") };
            Ok(vec![Replacement { start: at, end: at, text, description: format!("add {key}") }])
        }
        [entry] => {
            if block_of(entry).is_none() {
                return fail(
                    "COUNTRY_WRITE_LAYOUT_UNSUPPORTED",
                    format!("{key} in {} is not a block", source.path),
                    json!({ "key": key, "line": entry.key.line }),
                );
            }
            let range = source.entry_range(entry);
            let indent = line_indent(source.bytes(), range.start);
            let block = block_text(&entry.key.value, lines, &indent, &unit, newline);
            if source.text()[range.clone()] == block {
                return Ok(Vec::new());
            }
            Ok(vec![Replacement { start: range.start, end: range.end, text: block, description: format!("set {key}") }])
        }
        many => fail(
            "COUNTRY_WRITE_LAYOUT_UNSUPPORTED",
            format!("{key} is set {} times at the top level of {}, so the edit has no single place", many.len(), source.path),
            json!({ "key": key, "path": source.path, "lines": many.iter().map(|e| e.key.line).collect::<Vec<_>>() }),
        ),
    }
}

/// Edits a top-level block (`set_politics = { ... }`) key by key: each given key's value is set in
/// place or added before the close, and every other key, comment and blank line stays. With
/// `zero_others`, a key the call does not give is set to 0 (the popularities, which must add up to
/// 100 with the given ones). A missing block is added whole, from `lines`.
fn merge_top_level_block(source: &Source<'_>, key: &str, pairs: &[(String, String)], lines: &[String], zero_others: bool) -> WriteResult<Vec<Replacement>> {
    let root = &source.document.root;
    let found: Vec<&Entry> = root.assignments().filter(|e| e.key.value.eq_ignore_ascii_case(key)).collect();
    let entry = match found.as_slice() {
        [] => return set_top_level_block(source, key, lines),
        [entry] => *entry,
        many => {
            return fail(
                "COUNTRY_WRITE_LAYOUT_UNSUPPORTED",
                format!("{key} is set {} times at the top level of {}, so the edit has no single place", many.len(), source.path),
                json!({ "key": key, "path": source.path, "lines": many.iter().map(|e| e.key.line).collect::<Vec<_>>() }),
            );
        }
    };
    let Some(block) = block_of(entry) else {
        return fail("COUNTRY_WRITE_LAYOUT_UNSUPPORTED", format!("{key} in {} is not a block", source.path), json!({ "key": key, "line": entry.key.line }));
    };
    let mut edits = Vec::new();
    for (name, value) in pairs {
        edits.extend(set_in_block(source, block, name, value)?);
    }
    if zero_others {
        for other in block.assignments() {
            if pairs.iter().any(|(name, _)| *name == other.key.value) {
                continue;
            }
            match &other.value {
                Value::Scalar(value) if value.value != "0" => edits.push(Replacement {
                    start: value.start as usize,
                    end: value.end as usize,
                    text: "0".to_string(),
                    description: format!("set {} to 0", other.key.value),
                }),
                Value::Scalar(_) => {}
                Value::Block(_) => {
                    return fail(
                        "COUNTRY_WRITE_LAYOUT_UNSUPPORTED",
                        format!("{} in {key} is a block, not a value", other.key.value),
                        json!({ "key": other.key.value.to_string(), "line": other.key.line }),
                    );
                }
            }
        }
    }
    Ok(edits)
}

/// One level of indentation inside `block`, read from its first nested block; a tab when it has
/// none.
fn indent_unit(source: &Source<'_>, block: &Block<'_>) -> String {
    for entry in block.assignments() {
        let Some(inner) = block_of(entry) else { continue };
        let outer = line_indent(source.bytes(), entry.key.start as usize);
        for nested in inner.assignments() {
            if nested.key.line == entry.key.line {
                continue;
            }
            let deeper = line_indent(source.bytes(), nested.key.start as usize);
            if deeper.len() > outer.len() && deeper.starts_with(&outer) {
                return deeper[outer.len()..].to_string();
            }
        }
    }
    "\t".to_string()
}

/// The history edit from the scalar helper, as one more refusal code family.
fn scalar(source: &Source<'_>, key: &str, value: &str) -> WriteResult<Vec<Replacement>> {
    let replacements = set_top_level_scalar(source.text(), key, value)?;
    Ok(replacements.into_iter().filter(|r| source.text()[r.start..r.end] != r.text).collect())
}

fn country_edits(source: &Source<'_>, input: &CountryWriteInput) -> WriteResult<Vec<Replacement>> {
    let mut edits = Vec::new();
    if let Some(culture) = &input.graphical_culture {
        edits.extend(scalar(source, "graphical_culture", &culture.gfx)?);
        edits.extend(scalar(source, "graphical_culture_2d", &culture.two_d)?);
    }
    if let Some(color) = input.color {
        edits.extend(set_top_level_value(source, "color", &rgb_block(color))?);
    }
    Ok(edits)
}

fn history_edits(source: &Source<'_>, input: &CountryWriteInput) -> WriteResult<Vec<Replacement>> {
    let Some(history) = &input.history else { return Ok(Vec::new()) };
    if history.ideas.as_ref().is_some_and(|i| !i.is_empty()) || history.leader.is_some() {
        return fail(
            "COUNTRY_WRITE_FIELD_UNSUPPORTED",
            "update does not change add_ideas or the country leader of an existing history file; edit them with the idea and character tools",
            json!({}),
        );
    }
    let mut edits = Vec::new();
    if let Some(capital) = history.capital {
        edits.extend(scalar(source, "capital", &capital.to_string())?);
    }
    if let Some(oob) = &history.oob {
        edits.extend(scalar(source, "oob", &format!("\"{oob}\""))?);
    }
    if let Some(slots) = history.research_slots {
        edits.extend(scalar(source, "set_research_slots", &slots.to_string())?);
    }
    if let Some(stability) = history.stability {
        edits.extend(scalar(source, "set_stability", &number(stability))?);
    }
    if let Some(war_support) = history.war_support {
        edits.extend(scalar(source, "set_war_support", &number(war_support))?);
    }
    if let Some(technology) = history.technology.as_ref().filter(|t| !t.is_empty()) {
        let pairs: Vec<(String, String)> = technology.iter().map(|t| (t.id.clone(), t.level.to_string())).collect();
        edits.extend(merge_top_level_block(source, "set_technology", &pairs, &technology_lines(technology), false)?);
    }
    if let Some(politics) = &history.politics {
        let mut pairs = vec![("ruling_party".to_string(), politics.ruling_party.clone())];
        if let Some(date) = &politics.last_election {
            pairs.push(("last_election".to_string(), format!("\"{date}\"")));
        }
        if let Some(frequency) = politics.election_frequency {
            pairs.push(("election_frequency".to_string(), frequency.to_string()));
        }
        if let Some(allowed) = politics.elections_allowed {
            pairs.push(("elections_allowed".to_string(), if allowed { "yes" } else { "no" }.to_string()));
        }
        edits.extend(merge_top_level_block(source, "set_politics", &pairs, &politics_lines(politics), false)?);
    }
    if let Some(popularities) = history.popularities.as_ref().filter(|p| !p.is_empty()) {
        let pairs: Vec<(String, String)> = popularities.iter().map(|p| (p.ideology.clone(), p.value.to_string())).collect();
        edits.extend(merge_top_level_block(source, "set_popularities", &pairs, &popularity_lines(popularities), true)?);
    }
    // Recruited characters are added when the file does not recruit them yet; none is removed.
    let present: Vec<String> =
        assignments(&source.document.root, Some("recruit_character")).iter().filter_map(|e| scalar_of(e).map(|s| s.to_string())).collect();
    let missing: Vec<&String> = history.recruit_characters.iter().flatten().filter(|c| !present.contains(c)).collect();
    if !missing.is_empty() {
        let (at, indent, prefix) = top_level_insertion(source);
        let newline = source.newline();
        let lines: Vec<String> = missing.iter().map(|c| format!("{indent}recruit_character = {c}")).collect();
        let text = if prefix { format!("{newline}{}", lines.join(newline)) } else { format!("{}{newline}", lines.join(newline)) };
        edits.push(Replacement { start: at, end: at, text, description: "add recruit_character".to_string() });
    }
    Ok(edits)
}

/// The colours entry's value of `key` set to `rgb { r g b }`, or added before the entry's close.
fn set_colour(source: &Source<'_>, block: &Block<'_>, key: &str, color: Rgb) -> WriteResult<Vec<Replacement>> {
    let value = format!("rgb {}", rgb_block(color));
    let found = assignments(block, Some(key));
    match found.as_slice() {
        [] => Ok(vec![insert_in_block(source, block, &format!("{key} = {value}"), key)?]),
        [entry] => {
            let (start, end) = value_range(block, entry);
            if source.text()[start..end] == value {
                return Ok(Vec::new());
            }
            Ok(vec![Replacement { start, end, text: value, description: format!("set {key}") }])
        }
        many => fail(
            "COUNTRY_WRITE_LAYOUT_UNSUPPORTED",
            format!("{key} is set {} times in the entry, so the edit has no single place", many.len()),
            json!({ "key": key, "lines": many.iter().map(|e| e.key.line).collect::<Vec<_>>() }),
        ),
    }
}

/// A new line (or, for a block closed on its own line, a new item) just before a block's close.
fn insert_in_block(source: &Source<'_>, block: &Block<'_>, line: &str, what: &str) -> WriteResult<Replacement> {
    let Some(close) = source.close_range(block) else {
        return fail("COUNTRY_WRITE_LAYOUT_UNSUPPORTED", "The block has no closing brace", json!({}));
    };
    let bytes = source.bytes();
    let close_line = line_start(bytes, close.start);
    let description = format!("add {what}");
    if blank(&bytes[close_line..close.start]) && source.line_of(close.start) != block.start_line {
        let outer = line_indent(bytes, close.start);
        let inner = block
            .entries
            .first()
            .map(|item| line_indent(bytes, Source::item_start(item)))
            .filter(|i| i.len() > outer.len())
            .unwrap_or_else(|| format!("{outer}\t"));
        return Ok(Replacement { start: close_line, end: close_line, text: format!("{inner}{line}{}", source.newline()), description });
    }
    let spaced = bytes[..close.start].last().is_some_and(|b| *b == b' ' || *b == b'\t');
    Ok(Replacement { start: close.start, end: close.start, text: if spaced { format!("{line} ") } else { format!(" {line} ") }, description })
}

fn colors_edits(source: &Source<'_>, input: &CountryWriteInput) -> WriteResult<Vec<Replacement>> {
    let tag = input.tag.as_str();
    let found = top_level(source, tag);
    match input.operation {
        Operation::Add => {
            if let Some(first) = found.first() {
                return fail(
                    "COUNTRY_WRITE_TAG_EXISTS",
                    format!("{tag} already has a colours entry in {}", source.path),
                    json!({ "tag": tag, "path": source.path, "line": first.key.line }),
                );
            }
            let color = input.color.expect("checked");
            Ok(vec![append_line(source, &colors_entry(tag, color, input.color_ui.unwrap_or(color)), format!("add {tag}"))])
        }
        Operation::Update => {
            if input.color.is_none() && input.color_ui.is_none() {
                return Ok(Vec::new());
            }
            match found.as_slice() {
                [] => {
                    let Some(color) = input.color else {
                        return fail("COUNTRY_WRITE_FIELD_REQUIRED", format!("{tag} has no colours entry; give color to add one"), json!({ "field": "color" }));
                    };
                    Ok(vec![append_line(source, &colors_entry(tag, color, input.color_ui.unwrap_or(color)), format!("add {tag}"))])
                }
                [entry] => {
                    let Some(block) = block_of(entry) else {
                        return fail("COUNTRY_WRITE_LAYOUT_UNSUPPORTED", format!("{tag} in {} is not a block", source.path), json!({ "line": entry.key.line }));
                    };
                    let mut edits = Vec::new();
                    if let Some(color) = input.color {
                        edits.extend(set_colour(source, block, "color", color)?);
                    }
                    if let Some(color_ui) = input.color_ui {
                        edits.extend(set_colour(source, block, "color_ui", color_ui)?);
                    }
                    Ok(edits)
                }
                many => not_found_or_duplicate(source, tag, many.len()),
            }
        }
        Operation::Remove => Ok(found.iter().map(|entry| remove_edit(source, tag, entry.key.start as usize, entry.end() as usize, true)).collect()),
    }
}

/// Every `bookmark = { ... }` block of every top-level `bookmarks = { ... }` block.
fn bookmarks<'b, 'a>(source: &'b Source<'a>) -> WriteResult<Vec<&'b Block<'a>>> {
    let wrappers = assignments(&source.document.root, Some("bookmarks"));
    if wrappers.is_empty() {
        return fail(
            "COUNTRY_WRITE_BOOKMARK_UNSAFE",
            format!("{} has no bookmarks = {{ }} block", source.path),
            json!({ "path": source.path, "reason": "no_bookmarks_block" }),
        );
    }
    Ok(wrappers.iter().filter_map(|w| block_of(w)).flat_map(|w| assignments(w, Some("bookmark")).into_iter().filter_map(block_of)).collect())
}

fn bookmark_name(block: &Block<'_>) -> Option<String> {
    assignments(block, Some("name")).first().and_then(|e| scalar_of(e)).map(|s| s.to_string())
}

fn bookmark_edits(source: &Source<'_>, input: &CountryWriteInput) -> WriteResult<Vec<Replacement>> {
    let tag = input.tag.as_str();
    let spec = input.bookmark.as_ref();
    let all = bookmarks(source)?;
    let wanted = spec.and_then(|s| s.name.as_deref());
    let chosen: Vec<&Block> = match wanted {
        Some(name) => all.iter().copied().filter(|b| bookmark_name(b).as_deref() == Some(name)).collect(),
        None => all.clone(),
    };
    if let Some(name) = wanted {
        if chosen.is_empty() {
            return fail(
                "COUNTRY_WRITE_BOOKMARK_NOT_FOUND",
                format!("{} has no bookmark named {name}; it has {}", source.path, listed(&all.iter().filter_map(|b| bookmark_name(b)).collect::<Vec<_>>())),
                json!({ "path": source.path, "name": name, "bookmarks": all.iter().filter_map(|b| bookmark_name(b)).collect::<Vec<_>>() }),
            );
        }
        if chosen.len() > 1 {
            return fail(
                "COUNTRY_WRITE_BOOKMARK_UNSAFE",
                format!("{} has {} bookmarks named {name}", source.path, chosen.len()),
                json!({ "path": source.path, "name": name, "reason": "duplicate_name" }),
            );
        }
    }
    match input.operation {
        Operation::Remove => {
            let mut edits = Vec::new();
            for bookmark in &chosen {
                if assignments(bookmark, Some("default_country")).iter().any(|e| scalar_of(e).as_deref() == Some(tag)) {
                    return fail(
                        "COUNTRY_WRITE_BOOKMARK_UNSAFE",
                        format!(
                            "{tag} is the default country of bookmark {}; choose another default_country first",
                            bookmark_name(bookmark).unwrap_or_default()
                        ),
                        json!({ "path": source.path, "reason": "default_country" }),
                    );
                }
                for entry in assignments(bookmark, Some(tag)) {
                    edits.push(remove_edit(source, tag, entry.key.start as usize, entry.end() as usize, false));
                }
            }
            Ok(edits)
        }
        Operation::Add | Operation::Update => {
            let Some(bookmark) = chosen.first().copied().filter(|_| wanted.is_some()) else {
                return required("bookmark.name", "to find the bookmark");
            };
            let entries = assignments(bookmark, Some(tag));
            match (input.operation, entries.as_slice()) {
                (Operation::Add, [first, ..]) => fail(
                    "COUNTRY_WRITE_BOOKMARK_UNSAFE",
                    format!("{tag} is already listed in bookmark {}", wanted.unwrap_or_default()),
                    json!({ "path": source.path, "reason": "already_listed", "line": first.key.line }),
                ),
                (_, []) => {
                    if spec.and_then(|s| s.ideology.as_ref()).is_none() {
                        return required("bookmark.ideology", "to list the country in a bookmark");
                    }
                    Ok(vec![insert_country(source, bookmark, &bookmark_country(input))?])
                }
                (_, [entry]) => update_country(source, entry, spec.expect("bookmark given")),
                (_, many) => fail(
                    "COUNTRY_WRITE_BOOKMARK_UNSAFE",
                    format!("{tag} is listed {} times in bookmark {}, so the edit has no single entry", many.len(), wanted.unwrap_or_default()),
                    json!({ "path": source.path, "reason": "listed_twice", "lines": many.iter().map(|e| e.key.line).collect::<Vec<_>>() }),
                ),
            }
        }
    }
}

/// A country added to a bookmark: a major before the `"---"` entry, a minor before the weather
/// effect, either before the bookmark's close when the anchor is missing.
fn insert_country(source: &Source<'_>, bookmark: &Block<'_>, country: &BookmarkCountry) -> WriteResult<Replacement> {
    let bytes = source.bytes();
    let newline = source.newline();
    let anchor = |key: &str| bookmark.assignments().find(|e| e.key.value == key).map(|e| e.key.start as usize);
    let at = if country.minor { anchor("effect") } else { anchor("---").or_else(|| anchor("effect")) };
    let close = source.close_range(bookmark).map(|r| r.start);
    let Some(at) = at.or(close) else {
        return fail("COUNTRY_WRITE_BOOKMARK_UNSAFE", "The bookmark has no closing brace", json!({ "path": source.path, "reason": "unclosed" }));
    };
    let line = line_start(bytes, at);
    if !blank(&bytes[line..at]) {
        return fail(
            "COUNTRY_WRITE_BOOKMARK_UNSAFE",
            "The place for the country shares its line with other text",
            json!({ "path": source.path, "reason": "shared_line", "line": source.line_of(at) }),
        );
    }
    let first = bookmark.entries.first().map(|item| line_indent(bytes, Source::item_start(item)));
    let outer = close.map(|c| line_indent(bytes, c)).unwrap_or_default();
    let indent = first.filter(|i| i.len() > outer.len()).unwrap_or_else(|| format!("{outer}\t"));
    let unit = indent.strip_prefix(&outer).filter(|u| !u.is_empty()).unwrap_or("\t").to_string();
    let block = bookmark_country_block(country, &indent, &unit, newline);
    Ok(Replacement { start: line, end: line, text: format!("{indent}{block}{newline}"), description: format!("add {} to the bookmark", country.tag) })
}

/// `key = value` inside a block: the value replaced, or a new item before the close.
fn set_in_block(source: &Source<'_>, block: &Block<'_>, key: &str, value: &str) -> WriteResult<Vec<Replacement>> {
    let found = assignments(block, Some(key));
    match found.as_slice() {
        [] => Ok(vec![insert_in_block(source, block, &format!("{key} = {value}"), key)?]),
        [entry] => {
            let (start, end) = value_range(block, entry);
            if source.text()[start..end] == *value {
                return Ok(Vec::new());
            }
            Ok(vec![Replacement { start, end, text: value.to_string(), description: format!("set {key}") }])
        }
        many => fail(
            "COUNTRY_WRITE_LAYOUT_UNSUPPORTED",
            format!("{key} is set {} times in the entry, so the edit has no single place", many.len()),
            json!({ "key": key, "lines": many.iter().map(|e| e.key.line).collect::<Vec<_>>() }),
        ),
    }
}

fn update_country(source: &Source<'_>, entry: &Entry<'_>, spec: &BookmarkSpec) -> WriteResult<Vec<Replacement>> {
    let Some(block) = block_of(entry) else {
        return fail(
            "COUNTRY_WRITE_BOOKMARK_UNSAFE",
            "The country entry of the bookmark is not a block",
            json!({ "path": source.path, "reason": "not_a_block" }),
        );
    };
    let mut edits = Vec::new();
    if let Some(history) = &spec.history {
        edits.extend(set_in_block(source, block, "history", &format!("\"{history}\""))?);
    }
    if let Some(ideology) = &spec.ideology {
        edits.extend(set_in_block(source, block, "ideology", ideology)?);
    }
    match spec.role {
        Some(Role::Minor) => edits.extend(set_in_block(source, block, "minor", "yes")?),
        Some(Role::Major) => {
            for minor in assignments(block, Some("minor")) {
                edits.push(remove_edit(source, "minor", minor.key.start as usize, minor.end() as usize, false));
            }
        }
        None => {}
    }
    Ok(edits)
}

#[cfg(test)]
mod tests;
