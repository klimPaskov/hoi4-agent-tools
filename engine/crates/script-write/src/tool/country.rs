//! `tool.country_write`: add, update or remove one country in one call.
//!
//! Ported from `src/hoi4_agent_tools/country/write-operations.ts` (`computeCountryWrite`,
//! `refuseStillReferenced`, `summarize`, `previewCountryWrite`, `prepareCountryWrite`,
//! `completeCountryWrite`) and `write-plan.ts`, commit `b55a8aad`. The plan of each file is the
//! crate's `country::plan_country_write`; the names come from the localisation writer of this
//! module; everything is written through one rewrite.
//!
//! Difference from the TypeScript: the three-letter script names the game documents are read from
//! the `## name` headings of `documentation/**/effects_documentation.md` and
//! `triggers_documentation.md` of the game folder here, where the TypeScript asked the reference
//! index for the `game_doc` sections. Tables of identifier rows in those files, which the index
//! also turns into sections, are not read, so a name that only such a row documents is missed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use hoi4_artifacts::diff::{DIFF_CONTEXT_LINES, TextDiffOptions, unified_text_diff};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::{RootKind, ScannedFile, SymbolKind};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read};
use super::localisation::{Plan as LocalisationPlan, plan_add};
use super::{flag, parse_request, text, warning};
use crate::country::{self, CountryWriteInput};
use crate::source::{Decoded, Source, WriteResult, assignments, fail};

const SPEC: Spec = Spec {
    operation_kind: "country-changes",
    check_slug: "country",
    noun: "country files",
    preview_code: "COUNTRY_WRITE_PREVIEW",
    applied_code: "COUNTRY_WRITE_APPLIED",
    unchanged_code: "COUNTRY_WRITE_UNCHANGED",
    blocked_code: "COUNTRY_WRITE_BLOCKED",
    inline_paths: 16,
    nothing_code: None,
};

const DIFF_BUDGET_UNITS: usize = 9_000;
const MAX_LISTED: usize = 30;
const MAX_REFERENCES: usize = 20;
const MAX_STEM: usize = 80;
/// The tag count at which one measured game build overflowed its flag sheet (ADR 0069).
const TAG_COUNT_WARNING: usize = 439;
const COLORS_FILE: &str = "common/countries/colors.txt";

/// A list for a refusal message: at most 20 entries, then a count.
fn listed(entries: &[String], total: usize) -> String {
    let shown: Vec<&String> = entries.iter().take(20).collect();
    if shown.is_empty() {
        return "none".to_owned();
    }
    let more = total.saturating_sub(shown.len());
    let joined = shown.iter().map(|entry| entry.as_str()).collect::<Vec<_>>().join(", ");
    if more > 0 { format!("{joined} and {more} more") } else { joined }
}

fn is_device_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    let stem = lower.split('.').next().unwrap_or_default();
    matches!(stem, "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt")) && stem.len() == 4 && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// A file the tool may create, `<folder>/<name>.txt` directly under `folder`.
fn new_path_under(file: &str, folder: &str, field: &str, what: &str) -> WriteResult<String> {
    let replaced = file.replace('\\', "/");
    let path = replaced.strip_prefix("./").unwrap_or(&replaced).to_owned();
    let name: String = path.chars().skip(folder.chars().count() + 1).collect();
    let stem_len = name.chars().count().saturating_sub(4);
    let stem: String = name.chars().take(stem_len).collect();
    let invalid = !normalized(&path).starts_with(&format!("{folder}/"))
        || name.contains('/')
        || !name.to_lowercase().ends_with(".txt")
        || name.chars().count() <= 4
        || name.chars().any(|ch| ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        || is_device_name(&name)
        || stem.ends_with([' ', '.']);
    if invalid {
        return fail("COUNTRY_WRITE_FILE_INVALID", format!("{file} is not {what}"), json!({ "field": field, "file": file }));
    }
    Ok(format!("{folder}/{name}"))
}

/// `slug` of create_world: letters, digits, space, `_` and `-`.
pub fn country_slug(name: &str) -> String {
    let kept: String = name.chars().filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '_' | '-')).collect();
    let trimmed = kept.trim();
    if trimmed.is_empty() { "Country".to_owned() } else { trimmed.to_owned() }
}

fn active_files(snapshot: &Snapshot) -> Vec<&ScannedFile> {
    snapshot.index.files.iter().filter(|file| file.shadowed_by.is_none()).collect()
}

fn active_at<'a>(snapshot: &'a Snapshot, path: &str) -> Option<&'a ScannedFile> {
    let wanted = normalized(path);
    active_files(snapshot).into_iter().find(|file| normalized(&file.relative) == wanted)
}

fn mod_at<'a>(snapshot: &'a Snapshot, path: &str) -> Option<&'a ScannedFile> {
    let wanted = normalized(path);
    active_files(snapshot).into_iter().find(|file| file.kind == RootKind::Mod && normalized(&file.relative) == wanted)
}

fn is_tag_file(relative: &str) -> bool {
    let name = normalized(relative);
    name.strip_prefix("common/country_tags/").is_some_and(|rest| !rest.contains('/') && rest.ends_with(".txt") && rest.len() > 4)
}

fn is_direct_txt(relative: &str, folder: &str) -> bool {
    let name = normalized(relative);
    name.strip_prefix(folder).is_some_and(|rest| !rest.contains('/') && rest.ends_with(".txt") && rest.len() > 4)
}

struct TagFile<'a> {
    file: &'a ScannedFile,
    dynamic: bool,
    tags: BTreeMap<String, String>,
}

fn tag_files<'a>(snapshot: &'a Snapshot) -> WriteResult<Vec<TagFile<'a>>> {
    let mut out = Vec::new();
    for file in active_files(snapshot) {
        if !is_tag_file(&file.relative) {
            continue;
        }
        let content = read(file)?;
        let decoded = Decoded::new(&content.bytes);
        let source = Source::new(&decoded, &file.display);
        let entries = assignments(&source.document.root, None);
        let dynamic = entries.iter().any(|entry| entry.key.value == "dynamic_tags" && crate::source::scalar_of(entry).as_deref() == Some("yes"));
        let mut tags = BTreeMap::new();
        for entry in entries {
            let key = entry.key.value.as_ref();
            if key.len() == 3
                && key.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
                && let Some(value) = crate::source::scalar_of(entry)
            {
                tags.insert(key.to_owned(), value.to_string());
            }
        }
        out.push(TagFile { file, dynamic, tags });
    }
    Ok(out)
}

fn cultures(snapshot: &Snapshot) -> WriteResult<Vec<String>> {
    let Some(file) = active_at(snapshot, "common/graphicalculturetype.txt") else { return Ok(Vec::new()) };
    let content = read(file)?;
    let decoded = Decoded::new(&content.bytes);
    let mut cleaned = String::new();
    let mut in_comment = false;
    for ch in decoded.text.chars() {
        if ch == '#' {
            in_comment = true;
            cleaned.push(' ');
        } else if matches!(ch, '\r' | '\n') {
            in_comment = false;
            cleaned.push(ch);
        } else if !in_comment {
            cleaned.push(ch);
        }
    }
    let mut words: BTreeSet<String> = BTreeSet::new();
    for word in cleaned.split_whitespace() {
        if word.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
            words.insert(word.to_owned());
        }
    }
    Ok(words.into_iter().collect())
}

fn ideologies(snapshot: &Snapshot) -> WriteResult<Vec<String>> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for file in active_files(snapshot) {
        if !is_direct_txt(&file.relative, "common/ideologies/") {
            continue;
        }
        let content = read(file)?;
        let decoded = Decoded::new(&content.bytes);
        let source = Source::new(&decoded, &file.display);
        for wrapper in assignments(&source.document.root, Some("ideologies")) {
            if let Some(block) = crate::source::block_of(wrapper) {
                for entry in assignments(block, None) {
                    if crate::source::block_of(entry).is_some() {
                        names.insert(entry.key.value.to_string());
                    }
                }
            }
        }
    }
    Ok(names.into_iter().collect())
}

fn states(snapshot: &Snapshot) -> Vec<u32> {
    let mut ids: BTreeSet<u32> = BTreeSet::new();
    for symbol in &snapshot.index.symbols {
        if symbol.kind == SymbolKind::State
            && !symbol.overridden
            && !symbol.id.is_empty()
            && symbol.id.bytes().all(|byte| byte.is_ascii_digit())
            && let Ok(number) = symbol.id.parse::<u32>()
        {
            ids.insert(number);
        }
    }
    ids.into_iter().collect()
}

/// History files of a tag: the game matches `history/countries/<TAG> - <name>.txt` by its prefix.
fn history_files<'a>(snapshot: &'a Snapshot, tag: &str) -> Vec<&'a ScannedFile> {
    active_files(snapshot)
        .into_iter()
        .filter(|file| {
            let name = normalized(&file.relative);
            if !name.starts_with("history/countries/") || !name.ends_with(".txt") {
                return false;
            }
            let base = file.relative.replace('\\', "/");
            let base = base.rsplit('/').next().unwrap_or_default();
            base.strip_prefix(tag).is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '.', '_', '-']))
        })
        .collect()
}

/// The lines of a Clausewitz text that name the tag as a token outside comments.
fn token_lines(text: &str, tag: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    let mut index = 0;
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut at = 0;
    let mut pieces: Vec<&str> = Vec::new();
    while at < bytes.len() {
        match bytes[at] {
            b'\n' => {
                pieces.push(&text[start..at]);
                start = at + 1;
            }
            b'\r' => {
                pieces.push(&text[start..at]);
                if bytes.get(at + 1) == Some(&b'\n') {
                    at += 1;
                }
                start = at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    pieces.push(&text[start..]);
    for line in pieces {
        index += 1;
        let mut code = String::new();
        let mut quoted = false;
        for ch in line.chars() {
            if ch == '"' {
                quoted = !quoted;
            }
            if ch == '#' && !quoted {
                break;
            }
            code.push(ch);
        }
        let mut from = 0;
        while let Some(found) = code[from..].find(tag) {
            let begin = from + found;
            let end = begin + tag.len();
            let before = code[..begin].chars().next_back();
            let after = code[end..].chars().next();
            let word = |ch: Option<char>| ch.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
            if !word(before) && !word(after) {
                lines.push(index);
                break;
            }
            from = begin + 1;
        }
    }
    lines
}

/// The three-letter names the installed game documents as effects or triggers, upper-cased.
fn reserved_names(workspace: &ToolWorkspace) -> Option<Vec<String>> {
    let game = workspace.game_root.as_deref()?;
    let mut effect: BTreeSet<String> = BTreeSet::new();
    let mut trigger: BTreeSet<String> = BTreeSet::new();
    fn walk(directory: &Path, effect: &mut BTreeSet<String>, trigger: &mut BTreeSet<String>) {
        let Ok(listing) = fs::read_dir(directory) else { return };
        let mut entries: Vec<_> = listing.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if file_type.is_dir() {
                walk(&entry.path(), effect, trigger);
            } else if name == "effects_documentation.md" || name == "triggers_documentation.md" {
                let Ok(bytes) = fs::read(entry.path()) else { continue };
                let content = String::from_utf8_lossy(&bytes);
                let target = if name == "effects_documentation.md" { &mut *effect } else { &mut *trigger };
                let mut fence: Option<(char, usize)> = None;
                for line in content.trim_start_matches('\u{feff}').split('\n') {
                    let line = line.trim_end_matches('\r');
                    let trimmed = line.trim_start();
                    let marker = trimmed
                        .chars()
                        .next()
                        .filter(|ch| matches!(ch, '`' | '~'))
                        .map(|ch| (ch, trimmed.chars().take_while(|c| *c == ch).count()))
                        .filter(|(_, count)| *count >= 3 && line.len() - trimmed.len() <= 3);
                    if fence.is_none() && marker.is_some() {
                        fence = marker;
                        continue;
                    }
                    if let Some(open) = fence {
                        if marker.is_some_and(|(ch, count)| ch == open.0 && count >= open.1 && trimmed.trim_start_matches(open.0).trim().is_empty()) {
                            fence = None;
                        }
                        continue;
                    }
                    let hashes = line.chars().take_while(|ch| *ch == '#').count();
                    if (1..=6).contains(&hashes) && line[hashes..].starts_with(char::is_whitespace) {
                        let heading = line[hashes..].trim().trim_end_matches('#').trim();
                        let valid = !heading.is_empty()
                            && heading.len() <= 256
                            && heading.chars().next().is_some_and(|ch| ch.is_ascii_lowercase() || ch == '_')
                            && heading.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_');
                        if valid {
                            target.insert(heading.to_owned());
                        }
                    }
                }
            }
        }
    }
    walk(&Path::new(game).join("documentation"), &mut effect, &mut trigger);
    if effect.is_empty() && trigger.is_empty() {
        return None;
    }
    let mut names: BTreeSet<String> = BTreeSet::new();
    for name in effect.into_iter().chain(trigger) {
        let bytes = name.as_bytes();
        if bytes.len() == 3 && bytes[0].is_ascii_lowercase() && bytes[1..].iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()) {
            names.insert(name.to_uppercase());
        }
    }
    Some(names.into_iter().collect())
}

struct PlannedChange {
    plan: country::CountryWritePlan,
    diff: String,
    /// The mod file the change replaces; absent when it creates the file.
    before: Option<Vec<u8>>,
}

struct Known {
    tags: Vec<String>,
    reserved: Vec<String>,
    states: Vec<u32>,
    cultures: Vec<String>,
    ideologies: Vec<String>,
}

fn localisation_entries(arguments: &Map<String, Value>) -> Vec<(String, String)> {
    let tag = text(arguments, "tag").unwrap_or_default();
    let adding = text(arguments, "operation") == Some("add");
    let mut entries: Vec<(String, String)> = Vec::new();
    let name = text(arguments, "name");
    let mut add = |key: String, value: Option<&str>| {
        if let Some(value) = value {
            entries.push((key, value.to_owned()));
        }
    };
    add(tag.to_owned(), name);
    add(format!("{tag}_ADJ"), text(arguments, "adjective").or(if adding { name } else { None }));
    add(format!("{tag}_DEF"), text(arguments, "definition").or(if adding { name } else { None }));
    if let Some(variants) = arguments.get("ideologyNames").and_then(Value::as_array) {
        for variant in variants {
            let ideology = variant.get("ideology").and_then(Value::as_str).unwrap_or_default();
            add(format!("{tag}_{ideology}"), variant.get("name").and_then(Value::as_str));
            add(format!("{tag}_{ideology}_ADJ"), variant.get("adjective").and_then(Value::as_str));
            add(format!("{tag}_{ideology}_DEF"), variant.get("definition").and_then(Value::as_str));
        }
    }
    entries
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let tag = text(&arguments, "tag").unwrap_or_default().to_owned();
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let apply = flag(&arguments, "apply");
    let ideology_names: Vec<Value> = arguments.get("ideologyNames").and_then(Value::as_array).cloned().unwrap_or_default();
    let history = arguments.get("history").cloned();
    let bookmark = arguments.get("bookmark").cloned();

    let mut flag_names: Vec<String> = vec![tag.clone()];
    for entry in &ideology_names {
        let name = format!("{tag}_{}", entry.get("ideology").and_then(Value::as_str).unwrap_or_default());
        if !flag_names.contains(&name) {
            flag_names.push(name);
        }
    }
    if let Some(party) = history.as_ref().and_then(|history| history.pointer("/politics/rulingParty")).and_then(Value::as_str) {
        let name = format!("{tag}_{party}");
        if !flag_names.contains(&name) {
            flag_names.push(name);
        }
    }
    let flag_patterns: Vec<String> =
        flag_names.iter().flat_map(|name| ["", "medium/", "small/"].map(|folder| format!("gfx/flags/{folder}{name}.tga"))).collect();
    let mut patterns: Vec<&str> = vec![
        "common/country_tags/*.txt",
        "common/countries/**/*.txt",
        "common/graphicalculturetype.txt",
        "common/ideologies/*.txt",
        "common/bookmarks/*.txt",
        "common/characters/**/*.txt",
        "history/countries/*.txt",
        "history/states/*.txt",
        "history/units/*.txt",
        "localisation/english/**/*.{yml,yaml}",
        "localisation/*.{yml,yaml}",
    ];
    patterns.extend(flag_patterns.iter().map(String::as_str));
    let snapshot = Snapshot::scan(&workspace, &patterns)?;
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let tag_sources = tag_files(&snapshot)?;
    let mut all_tags: Vec<String> = tag_sources.iter().flat_map(|source| source.tags.keys().cloned()).collect::<BTreeSet<_>>().into_iter().collect();
    all_tags.sort();
    let reserved = reserved_names(&workspace);
    if reserved.is_none() && operation == "add" {
        diagnostics.push(warning(
            "COUNTRY_WRITE_RESERVED_NAMES_UNAVAILABLE",
            "The game documentation is not available, so the tag was not checked against the script names it lists".to_owned(),
            json!({}),
        ));
    }
    let known = Known {
        tags: all_tags.clone(),
        reserved: reserved.unwrap_or_default(),
        states: states(&snapshot),
        cultures: cultures(&snapshot)?,
        ideologies: ideologies(&snapshot)?,
    };
    for (field, empty) in [("states", known.states.is_empty()), ("cultures", known.cultures.is_empty()), ("ideologies", known.ideologies.is_empty())] {
        if empty {
            diagnostics.push(warning(
                "COUNTRY_WRITE_CHECK_SKIPPED",
                format!("No {field} were found in the active sources, so the {field} the call names were not checked"),
                json!({ "field": field }),
            ));
        }
    }
    // The per-ideology names reach only the localisation writer, so their ideologies are checked here.
    for entry in &ideology_names {
        let ideology = entry.get("ideology").and_then(Value::as_str).unwrap_or_default();
        if !known.ideologies.is_empty() && !known.ideologies.iter().any(|name| name == ideology) {
            return fail(
                "COUNTRY_WRITE_IDEOLOGY_UNKNOWN",
                format!(
                    "{ideology} is not an ideology of the active common/ideologies files; they define {}",
                    listed(&known.ideologies, known.ideologies.len())
                ),
                json!({ "field": "ideologyNames", "ideology": ideology, "known": known.ideologies }),
            );
        }
    }
    let declaring: Vec<&TagFile<'_>> = tag_sources.iter().filter(|source| source.tags.contains_key(&tag)).collect();
    let mod_declaring: Vec<&&TagFile<'_>> = declaring.iter().filter(|source| source.file.kind == RootKind::Mod).collect();
    let mut changes: Vec<PlannedChange> = Vec::new();

    let engine_input = |target: &str, country_file: Option<&str>| -> Value {
        let mut input = Map::new();
        input.insert("operation".into(), json!(operation));
        input.insert("target".into(), json!(target));
        input.insert("tag".into(), json!(tag));
        if let Some(country_file) = country_file {
            input.insert("countryFile".into(), json!(country_file));
        }
        for key in ["graphicalCulture", "color", "colorUi", "history"] {
            if let Some(value) = arguments.get(key) {
                input.insert(key.into(), value.clone());
            }
        }
        if let Some(Value::Object(book)) = &bookmark {
            input.insert(
                "bookmark".into(),
                Value::Object(book.iter().filter(|(key, _)| key.as_str() != "file").map(|(key, value)| (key.clone(), value.clone())).collect()),
            );
        }
        input.insert(
            "known".into(),
            json!({ "tags": known.tags, "reservedNames": known.reserved, "states": known.states, "cultures": known.cultures, "ideologies": known.ideologies }),
        );
        Value::Object(input)
    };
    let plan_file =
        |changes: &mut Vec<PlannedChange>, target: &str, path: &str, read_from: Option<&ScannedFile>, country_file: Option<&str>| -> WriteResult<()> {
            let input: CountryWriteInput = serde_json::from_value(engine_input(target, country_file))
                .map_err(|error| crate::source::WriteError::new("invalid_request", format!("The country input is malformed: {error}"), json!({})))?;
            let bytes = match read_from {
                Some(file) => Some(read(file)?.bytes),
                None => None,
            };
            let plan = country::plan_country_write(bytes.as_deref(), path, &input)?;
            if plan.action == "unchanged" {
                return Ok(());
            }
            let before_text = bytes.as_deref().map(|bytes| Decoded::new(bytes).text).unwrap_or_default();
            let after_text = Decoded::new(&plan.bytes).text;
            let options = TextDiffOptions { max_matrix_cells: None, context: Some(DIFF_CONTEXT_LINES) };
            let diff = unified_text_diff(&before_text, &after_text, &format!("a/{path}"), &format!("b/{path}"), &options);
            let before = match mod_at(&snapshot, path) {
                Some(file) => Some(read(file)?.bytes),
                None => None,
            };
            changes.push(PlannedChange { plan, diff, before });
            Ok(())
        };

    if operation != "add" && mod_declaring.is_empty() {
        if let Some(first) = declaring.first() {
            return fail(
                "COUNTRY_WRITE_NOT_IN_MOD",
                format!("{tag} is defined by {}, not by the mod; the tool edits only the mod's countries", first.file.display),
                json!({ "tag": tag, "path": first.file.display }),
            );
        }
        return fail("COUNTRY_WRITE_TAG_NOT_FOUND", format!("{tag} is not a country tag of the active sources"), json!({ "tag": tag }));
    }

    let name = text(&arguments, "name");
    let stem: Option<String> = name.map(|name| format!("{tag} - {}", country_slug(name)));
    if operation == "add"
        && let Some(stem) = &stem
        && stem.encode_utf16().count() > MAX_STEM
    {
        return fail(
            "COUNTRY_WRITE_FILE_INVALID",
            format!(
                "The file name {stem}.txt from the country name is longer than {MAX_STEM} characters; give a shorter name and put the long form in definition"
            ),
            json!({ "field": "name", "stem": stem }),
        );
    }
    if operation == "add" {
        let stem = stem.clone().unwrap_or_default();
        let own_tag_files: Vec<&TagFile<'_>> = tag_sources.iter().filter(|source| source.file.kind == RootKind::Mod).collect();
        let tag_path: String;
        let tag_read: Option<&ScannedFile>;
        if let Some(tag_file) = text(&arguments, "tagFile") {
            let mut path = new_path_under(tag_file, "common/country_tags", "tagFile", "a .txt file directly under common/country_tags")?;
            tag_read = mod_at(&snapshot, &path);
            if let Some(existing) = tag_read {
                path = existing.relative.clone();
            }
            let lower = active_at(&snapshot, &path);
            if tag_read.is_none()
                && let Some(lower) = lower
            {
                return fail(
                    "COUNTRY_WRITE_TAG_FILE_SHADOWS",
                    format!(
                        "{path} is a file of {}; a mod file of the same name would replace every tag it declares. Name another file",
                        if lower.kind == RootKind::Game { "the game" } else { "a dependency" }
                    ),
                    json!({ "file": path }),
                );
            }
            tag_path = path;
        } else {
            let candidates: Vec<&&TagFile<'_>> = own_tag_files.iter().filter(|source| !source.dynamic).collect();
            if candidates.len() != 1 {
                let names: Vec<String> = candidates.iter().map(|source| source.file.relative.clone()).collect();
                return fail(
                    "COUNTRY_WRITE_TAG_FILE_REQUIRED",
                    if candidates.is_empty() {
                        "The mod has no common/country_tags file; name a new one with tagFile".to_owned()
                    } else {
                        format!(
                            "{} common/country_tags files of the mod declare tags; name one with tagFile: {}",
                            candidates.len(),
                            listed(&names, names.len())
                        )
                    },
                    json!({ "files": names.iter().take(20).collect::<Vec<_>>() }),
                );
            }
            tag_read = Some(candidates[0].file);
            tag_path = candidates[0].file.relative.clone();
        }
        // The tag plan goes first: the engine checks the tag and every value of the input there.
        plan_file(&mut changes, "tags", &tag_path, tag_read, Some(&format!("countries/{stem}.txt")))?;
        let country_path = format!("common/countries/{stem}.txt");
        if active_at(&snapshot, &country_path).is_some() {
            return fail("COUNTRY_WRITE_FILE_EXISTS", format!("{country_path} already exists"), json!({ "path": country_path }));
        }
        let existing_history = history_files(&snapshot, &tag);
        if let Some(first) = existing_history.first() {
            return fail("COUNTRY_WRITE_FILE_EXISTS", format!("{} already holds the history of {tag}", first.display), json!({ "path": first.display }));
        }
        plan_file(&mut changes, "country", &country_path, None, None)?;
    } else {
        let value = mod_declaring[0].tags.get(&tag).cloned().unwrap_or_default();
        let path = format!("common/{}", value.replace('\\', "/"));
        let file = mod_at(&snapshot, &path);
        if operation == "remove" {
            // Another tag may point at the same country file; deleting the mod's file would break that country.
            let mut sharing: Vec<String> = tag_sources
                .iter()
                .flat_map(|source| source.tags.iter())
                .filter(|(other, target)| **other != tag && normalized(&format!("common/{target}")) == normalized(&path))
                .map(|(other, _)| other.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            sharing.sort();
            if file.is_some() && !sharing.is_empty() {
                return fail(
                    "COUNTRY_WRITE_COUNTRY_FILE_SHARED",
                    format!(
                        "{path} is also the country file of {}, so removing {tag} cannot delete it; point {tag} at its own file first",
                        listed(&sharing, sharing.len())
                    ),
                    json!({ "tag": tag, "path": path, "tags": sharing }),
                );
            }
            for declared in &mod_declaring {
                plan_file(&mut changes, "tags", &declared.file.relative, Some(declared.file), None)?;
            }
            if let Some(file) = file {
                plan_file(&mut changes, "country", &file.relative, Some(file), None)?;
            } else {
                diagnostics.push(warning(
                    "COUNTRY_WRITE_COUNTRY_FILE_KEPT",
                    format!("The country file of {tag}, {path}, is not a file of the mod, so remove leaves it as it is"),
                    json!({ "tag": tag, "path": path }),
                ));
            }
        } else if arguments.contains_key("graphicalCulture") || arguments.contains_key("color") {
            let Some(file) = file else {
                return fail(
                    "COUNTRY_WRITE_NOT_IN_MOD",
                    format!("The country file of {tag}, {path}, is not a file of the mod"),
                    json!({ "tag": tag, "path": path }),
                );
            };
            plan_file(&mut changes, "country", &path, Some(file), None)?;
        }
    }

    // The colours entry: the mod's colors.txt, or a copy of the active one so its entries stay.
    let colors_active = active_at(&snapshot, COLORS_FILE);
    let colors_mod = mod_at(&snapshot, COLORS_FILE);
    if operation == "add" || arguments.contains_key("color") || arguments.contains_key("colorUi") {
        plan_file(&mut changes, "colors", colors_mod.map_or(COLORS_FILE, |file| file.relative.as_str()), colors_active, None)?;
        if colors_mod.is_none()
            && let Some(active) = colors_active
        {
            let mut copied = Diagnostic::new(
                "COUNTRY_WRITE_COLORS_COPIED",
                Severity::Info,
                Category::Validation,
                format!("The mod had no {COLORS_FILE}; it gets a copy of {} with the new entry, so the other countries keep their colours", active.display),
            );
            copied.details = json!({ "from": active.display }).as_object().cloned();
            diagnostics.push(copied);
        }
    } else if operation == "remove"
        && let Some(file) = colors_mod
    {
        plan_file(&mut changes, "colors", &file.relative, Some(file), None)?;
    }

    // The history file.
    if operation == "add" {
        plan_file(&mut changes, "history", &format!("history/countries/{}.txt", stem.clone().unwrap_or_default()), None, None)?;
    } else {
        let own: Vec<&ScannedFile> = history_files(&snapshot, &tag).into_iter().filter(|file| file.kind == RootKind::Mod).collect();
        if operation == "remove" {
            for file in own {
                plan_file(&mut changes, "history", &file.relative, Some(file), None)?;
            }
        } else if history.is_some() {
            if own.len() != 1 {
                let files: Vec<&String> = own.iter().map(|file| &file.relative).collect();
                return fail(
                    if own.is_empty() { "COUNTRY_WRITE_NOT_IN_MOD" } else { "COUNTRY_WRITE_LAYOUT_UNSUPPORTED" },
                    if own.is_empty() {
                        format!("The mod has no history/countries file for {tag}")
                    } else {
                        format!("{} history files of the mod belong to {tag}", own.len())
                    },
                    json!({ "tag": tag, "files": files }),
                );
            }
            plan_file(&mut changes, "history", &own[0].relative, Some(own[0]), None)?;
        }
    }

    // The bookmark.
    if let (Some(book), true) = (&bookmark, operation != "remove") {
        let file = book.get("file").and_then(Value::as_str).unwrap_or_default();
        let path = new_path_under(file, "common/bookmarks", "bookmark.file", "a .txt file directly under common/bookmarks")?;
        let existing = active_at(&snapshot, &path);
        if existing.is_none() && book.get("create").is_none() {
            return fail(
                "COUNTRY_WRITE_BOOKMARK_NOT_FOUND",
                format!("{path} does not exist; give bookmark.create to make a new bookmark there"),
                json!({ "file": path }),
            );
        }
        let target_path = mod_at(&snapshot, &path).map_or(path.clone(), |file| file.relative.clone());
        plan_file(&mut changes, "bookmark", &target_path, existing, None)?;
    } else if operation == "remove" {
        for file in active_files(&snapshot).into_iter().filter(|file| file.kind == RootKind::Mod) {
            if !is_direct_txt(&file.relative, "common/bookmarks/") {
                continue;
            }
            let content = read(file)?;
            if !token_lines(&Decoded::new(&content.bytes).text, &tag).is_empty() {
                plan_file(&mut changes, "bookmark", &file.relative, Some(file), None)?;
            }
        }
    }

    // Localisation, in the same transaction.
    let entries = if operation == "remove" { Vec::new() } else { localisation_entries(&arguments) };
    let mut localisation: Option<LocalisationPlan> = None;
    if !entries.is_empty() {
        let mut loc_arguments = Map::new();
        loc_arguments.insert("mode".into(), json!("add"));
        loc_arguments.insert("entries".into(), json!(entries.iter().map(|(key, value)| json!({ "key": key, "text": value })).collect::<Vec<_>>()));
        loc_arguments.insert("replace".into(), json!(operation == "update"));
        let plan = plan_add(&workspace, &loc_arguments)?;
        for skipped in &plan.skipped {
            diagnostics.push(warning(
                "COUNTRY_WRITE_LOCALISATION_KEPT",
                format!("{} already has text, which add keeps; update replaces it", skipped.key),
                json!({ "key": skipped.key, "reason": skipped.reason }),
            ));
        }
        localisation = Some(plan);
    }

    // Warnings: what the country refers to and the mod does not have.
    let mut missing_flags: Vec<String> = Vec::new();
    let mut missing_localisation: Vec<String> = Vec::new();
    let mut missing_characters: Vec<String> = Vec::new();
    let mut missing_oob: Vec<String> = Vec::new();
    let mut localisation_kept: Vec<String> = Vec::new();
    if operation != "remove" {
        for name in &flag_names {
            for folder in ["", "medium/", "small/"] {
                let path = format!("gfx/flags/{folder}{name}.tga");
                if active_at(&snapshot, &path).is_none() {
                    missing_flags.push(path);
                }
            }
        }
        if !missing_flags.is_empty() {
            diagnostics.push(warning(
                "COUNTRY_WRITE_FLAG_MISSING",
                format!(
                    "{} flag file(s) of {tag} are missing; the game shows a blank flag where no plain {tag} flag exists. Draw them with an image tool; this tool never draws placeholder art",
                    missing_flags.len()
                ),
                json!({ "paths": missing_flags.iter().take(MAX_LISTED).collect::<Vec<_>>() }),
            ));
        }
        let given: BTreeSet<&str> = entries.iter().map(|(key, _)| key.as_str()).collect();
        let mut text_keys: Vec<String> = Vec::new();
        if operation == "add" {
            text_keys.extend([tag.clone(), format!("{tag}_ADJ"), format!("{tag}_DEF")]);
        }
        if let Some(history_key) = bookmark.as_ref().and_then(|book| book.get("history")).and_then(Value::as_str) {
            text_keys.push(history_key.to_owned());
        }
        for key in text_keys {
            if !given.contains(key.as_str()) && snapshot.find(SymbolKind::Localisation, &format!("l_english:{key}")).is_none() {
                missing_localisation.push(key);
            }
        }
        if !missing_localisation.is_empty() {
            diagnostics.push(warning(
                "COUNTRY_WRITE_LOCALISATION_MISSING",
                format!("No English text is defined for {}; hoi4.localisation_write adds it", missing_localisation.join(", ")),
                json!({ "keys": missing_localisation.iter().take(MAX_LISTED).collect::<Vec<_>>() }),
            ));
        }
        if let Some(characters) = history.as_ref().and_then(|history| history.get("recruitCharacters")).and_then(Value::as_array) {
            for character in characters.iter().filter_map(Value::as_str) {
                if snapshot.find(SymbolKind::Leader, character).is_none() {
                    missing_characters.push(character.to_owned());
                }
            }
        }
        if !missing_characters.is_empty() {
            diagnostics.push(warning(
                "COUNTRY_WRITE_CHARACTER_UNDEFINED",
                format!(
                    "{} {} not defined; hoi4.character_write adds characters",
                    missing_characters.join(", "),
                    if missing_characters.len() == 1 { "is" } else { "are" }
                ),
                json!({ "characters": missing_characters }),
            ));
        }
        if let Some(oob) = history.as_ref().and_then(|history| history.get("oob")).and_then(Value::as_str)
            && active_at(&snapshot, &format!("history/units/{oob}.txt")).is_none()
        {
            missing_oob.push(format!("history/units/{oob}.txt"));
            diagnostics.push(warning(
                "COUNTRY_WRITE_OOB_MISSING",
                format!("history/units/{oob}.txt does not exist, so the country starts without the units it names"),
                json!({ "path": format!("history/units/{oob}.txt") }),
            ));
        }
        if operation == "add" && all_tags.len() + 1 > TAG_COUNT_WARNING {
            diagnostics.push(warning(
                "COUNTRY_WRITE_TAG_COUNT_HIGH",
                format!(
                    "The active sources will declare {} tags; one measured game build overflowed its flag sheet above {TAG_COUNT_WARNING}",
                    all_tags.len() + 1
                ),
                json!({ "tags": all_tags.len() + 1, "threshold": TAG_COUNT_WARNING }),
            ));
        }
    } else {
        for key in [tag.clone(), format!("{tag}_ADJ"), format!("{tag}_DEF")] {
            if snapshot.find(SymbolKind::Localisation, &format!("l_english:{key}")).is_some() {
                localisation_kept.push(key);
            }
        }
        refuse_still_referenced(&workspace, &tag, &changes)?;
    }

    // The files of the answer.
    struct Shown {
        path: String,
        action: &'static str,
        diff: String,
    }
    let mut shown: Vec<Shown> = changes
        .iter()
        .map(|change| Shown {
            path: change.plan.path.clone(),
            action: if change.plan.action == "delete" {
                "delete"
            } else if change.before.is_none() {
                "create"
            } else {
                "modify"
            },
            diff: change.diff.clone(),
        })
        .collect();
    if let Some(plan) = &localisation {
        for file in &plan.files {
            let before = file.before.as_deref().map(|bytes| Decoded::new(bytes).text).unwrap_or_default();
            let after = Decoded::new(&file.after).text;
            let options = TextDiffOptions { max_matrix_cells: None, context: Some(DIFF_CONTEXT_LINES) };
            shown.push(Shown {
                path: file.path.clone(),
                action: if file.create { "create" } else { "modify" },
                diff: unified_text_diff(&before, &after, &format!("a/{}", file.path), &format!("b/{}", file.path), &options),
            });
        }
    }
    let mut budget = DIFF_BUDGET_UNITS;
    let files: Vec<Value> = shown
        .iter()
        .take(16)
        .map(|file| {
            let length = file.diff.encode_utf16().count();
            let fits = length <= budget;
            let diff = if fits { file.diff.clone() } else { format!("{}\n", super::env::utf16_prefix(&file.diff, budget)) };
            budget = budget.saturating_sub(length);
            json!({ "path": file.path, "action": file.action, "diff": diff, "diffTruncated": !fits })
        })
        .collect();
    let mut data = Map::new();
    data.insert("operation".into(), json!(operation));
    data.insert("tag".into(), json!(tag));
    data.insert("files".into(), json!(files));
    data.insert(
        "missing".into(),
        json!({
            "flags": missing_flags.iter().take(MAX_LISTED).collect::<Vec<_>>(),
            "localisation": missing_localisation.iter().take(MAX_LISTED).collect::<Vec<_>>(),
            "characters": missing_characters.iter().take(MAX_LISTED).collect::<Vec<_>>(),
            "oob": missing_oob,
        }),
    );
    data.insert("localisationKept".into(), json!(localisation_kept.iter().take(MAX_LISTED).collect::<Vec<_>>()));

    let proposed: Vec<String> = shown.iter().map(|file| file.path.clone()).collect();
    let mut all_changes: Vec<Change> = Vec::new();
    for change in &changes {
        all_changes.push(Change {
            path: change.plan.path.clone(),
            before: change.before.clone(),
            after: change.plan.bytes.clone(),
            delete: change.plan.action == "delete",
        });
    }
    if let Some(plan) = localisation {
        for file in plan.files {
            all_changes.push(Change { path: file.path, before: file.before, after: file.after, delete: false });
        }
    }
    let prepared = Prepared {
        unchanged: files.is_empty(),
        proposed,
        summary: format!("{operation} {tag}"),
        operation_data: json!({ "tag": tag }),
        operation_id: format!("country-{operation}"),
        changes: all_changes,
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, apply, prepared)
}

/// Every mod file that still names the tag once the plan is applied blocks the removal.
fn refuse_still_referenced(workspace: &ToolWorkspace, tag: &str, changes: &[PlannedChange]) -> WriteResult<()> {
    let snapshot = Snapshot::scan_mod(workspace, &["common/**/*.txt", "history/**/*.txt", "events/**/*.txt"])?;
    let planned: BTreeMap<String, &PlannedChange> = changes.iter().map(|change| (normalized(&change.plan.path), change)).collect();
    let mut references: Vec<(String, usize)> = Vec::new();
    let mut total = 0;
    for file in snapshot.index.files.iter().filter(|file| file.shadowed_by.is_none()) {
        let change = planned.get(&normalized(&file.relative));
        if change.is_some_and(|change| change.plan.action == "delete") {
            continue;
        }
        let bytes = match change {
            Some(change) => change.plan.bytes.clone(),
            None => read(file)?.bytes,
        };
        for line in token_lines(&Decoded::new(&bytes).text, tag) {
            total += 1;
            if references.len() < MAX_REFERENCES {
                references.push((file.display.clone(), line));
            }
        }
    }
    if total > 0 {
        let shown: Vec<String> = references.iter().map(|(path, line)| format!("{path}:{line}")).collect();
        return fail(
            "COUNTRY_WRITE_STILL_REFERENCED",
            format!("{total} line(s) of other mod files still name {tag}; change or remove them first: {}", listed(&shown, total)),
            json!({ "tag": tag, "total": total, "references": references.iter().map(|(path, line)| json!({ "path": path, "line": line })).collect::<Vec<_>>() }),
        );
    }
    Ok(())
}
