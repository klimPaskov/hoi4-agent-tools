//! The reference tools: `hoi4.reference_search`, `hoi4.reference_read` and
//! `hoi4.reference_context`, a workspace-private, read-only index over the installed game
//! documentation, the HOI4 wiki pages and the user's script documentation.
//!
//! Adapted from `src/hoi4_agent_tools/reference/service.ts` (`ReferenceService`, `sectionize`,
//! `withoutComments`, `commandSummary`, `rowSummary`, `rank`). Files are cached by size and
//! modification time, so a repeated question reuses the hashed sections.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::docs_pack;
use crate::game_text::{GameText, command_texts, read_game_text};
use crate::hse;
use crate::known_mistakes::active_known_mistakes;
use crate::lines::read_bounded_json_lines;
use crate::paths::{canonical, is_within, relative};
use crate::ranking::{RankingIndex, SectionTerms, WHITESPACE, section_terms, text_terms};
use crate::util::{
    ToolError, ToolOutcome, arg_str, arg_u64, arguments, compare_code_units, diagnostic, envelope, extra_str, js_number, js_trim, js_trim_end,
    registration_kind, sha256_hex, truncate_utf16, utf16_len, workspace_of,
};

const MAX_FILES: usize = 512;
const MAX_FILE_BYTES: u64 = 2_000_000;
const MAX_TOTAL_BYTES: u64 = 32_000_000;
const MAX_SECTIONS: usize = 20_000;
const MAX_REFERENCE_METADATA_BYTES: usize = 24_000;
const PHRASE_CANDIDATES: usize = 60;
const EXACT_HEADING_SCORE: f64 = 1000.0;
const HIT_ID_LENGTH: usize = 16;
const HIT_REVISION_LENGTH: usize = 12;
const WIKI_FOLDER: &str = "hoi4_wiki";
const LEGACY_WIKI_FOLDER: &str = "paradox_wiki";
pub const DOCS_WORKSPACE_ID: &str = "docs";
const FETCH_DOCS_FIX: &str = "Run `hoi4-agent-tools-setup --fetch-docs` once to install the HOI4 wiki pages for documentation search";
const PHRASE_WEIGHT: u32 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    GameDoc,
    Wiki,
    ScriptDoc,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::GameDoc => "game_doc",
            Source::Wiki => "wiki",
            Source::ScriptDoc => "script_doc",
        }
    }

    fn order(self) -> i32 {
        match self {
            Source::GameDoc => 0,
            Source::Wiki => 1,
            Source::ScriptDoc => 2,
        }
    }

    fn parse(name: &str) -> Option<Source> {
        match name {
            "game_doc" => Some(Source::GameDoc),
            "wiki" => Some(Source::Wiki),
            "script_doc" => Some(Source::ScriptDoc),
            _ => None,
        }
    }
}

const ALL_SOURCES: [Source; 3] = [Source::GameDoc, Source::Wiki, Source::ScriptDoc];

pub struct IndexedSection {
    pub id: String,
    pub revision: String,
    pub source: Source,
    pub title: String,
    pub heading: String,
    pub path: String,
    pub relative_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub excerpt: String,
    pub authority: String,
    pub lines: Vec<String>,
    pub terms: Arc<SectionTerms>,
}

impl IndexedSection {
    /// The citation fields of a section, without its indexed text or term statistics.
    fn public(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("id".into(), json!(self.id));
        map.insert("revision".into(), json!(self.revision));
        map.insert("source".into(), json!(self.source.as_str()));
        map.insert("title".into(), json!(self.title));
        map.insert("heading".into(), json!(self.heading));
        map.insert("path".into(), json!(self.path));
        map.insert("startLine".into(), json!(self.start_line));
        map.insert("endLine".into(), json!(self.end_line));
        map.insert("excerpt".into(), json!(self.excerpt));
        map.insert("authority".into(), json!(self.authority));
        map
    }

    /// A section as a search or context hit: short handles, its file under its source's folder.
    fn hit(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("id".into(), json!(truncate_utf16(&self.id, HIT_ID_LENGTH)));
        map.insert("revision".into(), json!(truncate_utf16(&self.revision, HIT_REVISION_LENGTH)));
        map.insert("source".into(), json!(self.source.as_str()));
        map.insert("heading".into(), json!(self.heading));
        if self.title != self.heading {
            map.insert("title".into(), json!(self.title));
        }
        map.insert("path".into(), json!(truncate_utf16(&self.relative_path, 1024)));
        map.insert("startLine".into(), json!(self.start_line));
        map.insert("endLine".into(), json!(self.end_line));
        map.insert("excerpt".into(), json!(self.excerpt));
        map
    }
}

// ---------------------------------------------------------------------------------------------
// Text of a section

static COMMAND_SCOPES: LazyLock<Regex> = LazyLock::new(|| js_regex(r"(?i)^\*\s*Supported Scopes:\s*([^\n\r\x{2028}\x{2029}]+)$"));
static COMMAND_EXAMPLE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"(?i)^(?:examples?|usage)(?-u:\b)"));
static COMMAND_CODE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"[={}]\s*$|^[a-z_][a-z0-9_]*\s*="));
static BREAK_TAG: LazyLock<Regex> = LazyLock::new(|| js_regex(r"(?i)<br\s*/?>"));
static IDENTIFIER_ROW: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^\|\s*`?([A-Za-z_][A-Za-z0-9_@.:]*)`?\s*\|"));
static TABLE_SEPARATOR: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^\|\s*:?-{3,}"));
static FENCE_MARKER: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^\s*(`{3,}|~{3,})([^\n\r\x{2028}\x{2029}]*)$"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^(#{1,6})\s+([^\n\r\x{2028}\x{2029}]+?)\s*#*\s*$"));
static ANCHOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<a\b[^>]*></a>").expect("anchor"));
static LOG_HEADING: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^[A-Za-z_][A-Za-z0-9_.:-]*$"));
static INDENTED: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^\s+\S"));

/// A pattern with `\s` and `\S` meaning what they mean in JavaScript.
fn js_regex(pattern: &str) -> Regex {
    let not_space = format!("[^{WHITESPACE}]");
    let translated = pattern.replace(r"\S", &not_space).replace(r"\s", WHITESPACE);
    Regex::new(&translated).unwrap_or_else(|error| panic!("pattern {pattern}: {error}"))
}

/// The meaning of an installed-documentation command in one line, with the scopes it works in.
fn command_summary(lines: &[String]) -> Option<String> {
    let mut scopes: Option<String> = None;
    for raw in lines.iter().skip(1) {
        let line = js_trim(raw);
        if let Some(captures) = COMMAND_SCOPES.captures(line) {
            scopes = Some(js_trim(&captures[1]).to_owned());
            continue;
        }
        if line.is_empty() || line.starts_with("```") || line.starts_with('*') {
            continue;
        }
        if COMMAND_EXAMPLE.is_match(line) || COMMAND_CODE.is_match(line) {
            return None;
        }
        let meaning = truncate_utf16(&collapse_space(line), 200);
        return Some(match scopes {
            None => meaning,
            Some(scopes) => format!("{scopes}: {meaning}"),
        });
    }
    None
}

fn collapse_space(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for character in text.chars() {
        if crate::util::is_js_space(character) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(character);
            in_space = false;
        }
    }
    out
}

/// The meaning of a wiki table row: its description cell, without the markup.
fn row_summary(row: &str) -> Option<String> {
    let cells: Vec<&str> = row.split('|').map(js_trim).collect();
    let description = cells.get(4)?;
    if utf16_len(description) < 8 {
        return None;
    }
    let text = BREAK_TAG.replace_all(description, " ");
    let text: String = text.chars().filter(|c| *c != '`' && *c != '*').collect();
    Some(truncate_utf16(&collapse_space(&text), 200))
}

/// Up to three non-empty lines from `first`, trimmed to the 300-character excerpt bound.
fn snippet(lines: &[String], first: usize) -> String {
    let joined: Vec<&str> = lines.iter().skip(first).take(3).map(|line| js_trim(line)).filter(|line| !line.is_empty()).collect();
    truncate_utf16(&joined.join(" "), 300)
}

#[derive(Clone)]
struct Fence {
    character: char,
    length: usize,
    info: String,
}

fn fence_marker(line: &str) -> Option<Fence> {
    let captures = FENCE_MARKER.captures(line)?;
    let marker = &captures[1];
    Some(Fence { character: marker.chars().next()?, length: marker.chars().count(), info: js_trim(&captures[2]).to_owned() })
}

/// Inline code spans: `` (`+)[\s\S]*?\1 ``, found from a start position.
fn inline_code_at(line: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut start = from;
    while start < bytes.len() {
        if bytes[start] != b'`' {
            start += 1;
            continue;
        }
        let mut run = 0;
        while start + run < bytes.len() && bytes[start + run] == b'`' {
            run += 1;
        }
        for opener in (1..=run).rev() {
            let mut search = start + opener;
            while search + opener <= bytes.len() {
                if bytes[search..search + opener].iter().all(|b| *b == b'`') {
                    return Some((start, search + opener));
                }
                search += 1;
            }
        }
        start += 1;
    }
    None
}

/// `text.replace(/<!--[\s\S]*?-->/gu, '')`.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("<!--") {
        match rest[open + 4..].find("-->") {
            Some(close) => {
                out.push_str(&rest[..open]);
                rest = &rest[open + 4 + close + 3..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// Markdown lines with every HTML comment outside code blanked and every line kept.
pub fn without_comments(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut fence: Option<Fence> = None;
    let mut comment = false;
    for line in lines {
        if comment {
            out.push(String::new());
            comment = !line.contains("-->");
            continue;
        }
        let marker = fence_marker(line);
        if fence.is_some() || marker.is_some() {
            match &fence {
                None => fence = marker,
                Some(open) => {
                    if marker.as_ref().is_some_and(|marker| marker.character == open.character && marker.length >= open.length && marker.info.is_empty()) {
                        fence = None;
                    }
                }
            }
            out.push(line.clone());
            continue;
        }
        let leading = line.bytes().take_while(|b| *b == b' ').count().min(3);
        if line[leading.min(line.len())..].starts_with("<!--") && line.as_bytes().iter().take(3).take_while(|b| **b == b' ').count() >= leading {
            out.push(String::new());
            let open = line.find("<!--").unwrap_or(0);
            comment = !line[open + 4..].contains("-->");
            continue;
        }
        if !line.contains("<!--") {
            out.push(line.clone());
            continue;
        }
        let mut cleaned = String::new();
        let mut cursor = 0;
        let mut from = 0;
        while let Some((start, end)) = inline_code_at(line, from) {
            cleaned.push_str(&strip_comments(&line[cursor..start]));
            cleaned.push_str(&line[start..end]);
            cursor = end;
            from = end;
        }
        cleaned.push_str(&strip_comments(&line[cursor..]));
        out.push(js_trim_end(&cleaned).to_owned());
    }
    out
}

const WIKI_META_FILES: [&str; 6] = ["license.txt", "license.md", "sources.json", "sources.md", "manifest.json", "manifest.md"];

#[derive(Clone)]
struct SourceRoot {
    kind: Source,
    root: PathBuf,
    authority: &'static str,
    /// The folder the root must stay inside.
    authority_root: PathBuf,
}

/// `sectionize`: heading sections first, then one-line sections for table rows.
fn sectionize(root: &SourceRoot, canonical_root: &Path, file_path: &Path, content: &str, revision: &str) -> Vec<Arc<IndexedSection>> {
    let stripped = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let raw: Vec<String> = stripped.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned()).collect();
    let file_text = file_path.to_string_lossy();
    let lines = if file_text.to_lowercase().ends_with(".md") { without_comments(&raw) } else { raw };
    let relative_to_root = relative(&root.root, file_path);
    let relative_path = relative(canonical_root, file_path);
    let base = file_path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let title = {
        let lower = base.to_lowercase();
        let without_extension = if lower.ends_with(".md") || lower.ends_with(".log") {
            base[..base.len() - if lower.ends_with(".md") { 3 } else { 4 }].to_owned()
        } else {
            base.clone()
        };
        let spaced = without_extension.replace('_', " ");
        spaced.strip_suffix(" - Hearts of Iron 4 Wiki").map_or(spaced.clone(), str::to_owned)
    };
    let is_log = file_text.to_lowercase().ends_with(".log");
    let mut headings: Vec<(String, usize)> = Vec::new();
    let mut rows: Vec<(String, usize)> = Vec::new();
    let mut fence: Option<Fence> = None;
    for index in 0..lines.len() {
        let line = &lines[index];
        let marker = fence_marker(line);
        if fence.is_none() && marker.is_some() {
            fence = marker;
            continue;
        }
        if let Some(open) = &fence {
            if marker.as_ref().is_some_and(|marker| marker.character == open.character && marker.length >= open.length && marker.info.is_empty()) {
                fence = None;
            }
            continue;
        }
        if let Some(row) = IDENTIFIER_ROW.captures(line)
            && !TABLE_SEPARATOR.is_match(lines.get(index + 1).map_or("", String::as_str))
        {
            rows.push((row[1].to_owned(), index));
        }
        if let Some(captures) = HEADING.captures(line) {
            let heading = ANCHOR.replace_all(&captures[2], "");
            headings.push((js_trim(&heading).to_owned(), index));
        } else if root.kind == Source::ScriptDoc
            && is_log
            && LOG_HEADING.is_match(js_trim(line))
            && !line.chars().next().is_some_and(crate::util::is_js_space)
            && INDENTED.is_match(lines.get(index + 1).map_or("", String::as_str))
        {
            headings.push((js_trim(line).to_owned(), index));
        }
    }
    if headings.is_empty() || headings[0].1 > 0 {
        headings.insert(0, (title.clone(), 0));
    }
    let make = |heading: &str, start: usize, end: usize| -> Arc<IndexedSection> {
        let section_lines: Vec<String> = lines[start..end].to_vec();
        let id = sha256_hex(format!("{}\0{}\0{}\0{}", root.kind.as_str(), relative_to_root, start + 1, heading).as_bytes());
        let terms = Arc::new(section_terms(&title, heading, &section_lines));
        Arc::new(IndexedSection {
            id,
            revision: revision.to_owned(),
            source: root.kind,
            title: title.clone(),
            heading: truncate_utf16(heading, 512),
            path: file_text.clone().into_owned(),
            relative_path: relative_path.clone(),
            start_line: start + 1,
            end_line: end,
            excerpt: snippet(&section_lines, 0),
            authority: root.authority.to_owned(),
            lines: section_lines,
            terms,
        })
    };
    let mut sections: Vec<Arc<IndexedSection>> = Vec::with_capacity(headings.len() + rows.len());
    for (position, (heading, start)) in headings.iter().enumerate() {
        sections.push(make(heading, *start, headings.get(position + 1).map_or(lines.len(), |next| next.1)));
    }
    for (heading, start) in &rows {
        sections.push(make(heading, *start, start + 1));
    }
    sections
}

/// The shipped list of the extender, searched and read like a page of documentation.
fn extender_sections() -> &'static [Arc<IndexedSection>] {
    static SECTIONS: LazyLock<Vec<Arc<IndexedSection>>> = LazyLock::new(|| {
        let text = hse::document();
        let file = std::env::current_dir().unwrap_or_default().join(format!("{}.md", hse::SKILL_NAME));
        let folder = file.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        let root = SourceRoot {
            kind: Source::ScriptDoc,
            root: folder.clone(),
            authority: "HOI4 Script Extender abilities, shipped with this server",
            authority_root: folder.clone(),
        };
        sectionize(&root, &folder, &file, text, &sha256_hex(text.as_bytes()))
    });
    &SECTIONS
}

// ---------------------------------------------------------------------------------------------
// Roots and files

/// What the reference tools read from a workspace: its folders, not its write access.
pub struct Target {
    pub mod_root: PathBuf,
    pub game_root: Option<PathBuf>,
    pub wiki_root: Option<PathBuf>,
    pub script_docs_root: Option<PathBuf>,
    pub is_game: bool,
    pub docs_root: Option<PathBuf>,
}

impl Target {
    pub fn of(workspace: &ToolWorkspace) -> Target {
        Target {
            mod_root: PathBuf::from(&workspace.mod_root),
            game_root: workspace.game_root.as_ref().map(PathBuf::from),
            wiki_root: extra_str(workspace, "wikiRoot").map(PathBuf::from),
            script_docs_root: extra_str(workspace, "scriptDocsRoot").map(PathBuf::from),
            is_game: registration_kind(workspace) == "game",
            docs_root: extra_str(workspace, "docsRoot").map(PathBuf::from),
        }
    }

    fn game_root_or_self(&self) -> Option<PathBuf> {
        self.game_root.clone().or_else(|| self.is_game.then(|| self.mod_root.clone()))
    }
}

fn is_directory(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// `hoi4_wiki/` when the mod has it, otherwise the older `paradox_wiki/`.
fn mod_wiki_root(mod_root: &Path) -> Option<PathBuf> {
    [WIKI_FOLDER, LEGACY_WIKI_FOLDER].iter().map(|folder| mod_root.join(folder)).find(|path| is_directory(path))
}

fn source_roots(target: &Target, docs_pack_wiki: Option<&Path>) -> Vec<SourceRoot> {
    let mut roots = Vec::new();
    if let Some(game) = target.game_root_or_self() {
        roots.push(SourceRoot { kind: Source::GameDoc, root: game.clone(), authority: "Installed game documentation", authority_root: game });
    }
    let own = target.wiki_root.clone().or_else(|| mod_wiki_root(&target.mod_root));
    match (own, docs_pack_wiki) {
        (None, Some(wiki)) => {
            roots.push(SourceRoot { kind: Source::Wiki, root: wiki.to_path_buf(), authority: "HOI4 wiki (docs pack)", authority_root: wiki.to_path_buf() })
        }
        (own, _) => {
            let root = own.unwrap_or_else(|| target.mod_root.join(LEGACY_WIKI_FOLDER));
            roots.push(SourceRoot {
                kind: Source::Wiki,
                root,
                authority: "HOI4 wiki (kit)",
                authority_root: target.wiki_root.clone().unwrap_or_else(|| target.mod_root.clone()),
            });
        }
    }
    roots.push(SourceRoot {
        kind: Source::ScriptDoc,
        root: target.script_docs_root.clone().unwrap_or_else(|| target.mod_root.join("script_docs")),
        authority: "User-provided game script documentation",
        authority_root: target.script_docs_root.clone().unwrap_or_else(|| target.mod_root.clone()),
    });
    roots
}

/// Whether a root-relative file (lower case, forward slashes) matches the source's glob patterns.
fn matches_patterns(kind: Source, relative: &str) -> bool {
    let mut parts = relative.split('/');
    let first = parts.next().unwrap_or("");
    let rest = relative.len() > first.len();
    let name = relative.rsplit('/').next().unwrap_or("");
    match kind {
        Source::GameDoc => rest && ((first == "documentation" && name.ends_with(".md")) || (first == "common" && name.ends_with("documentation.md"))),
        Source::Wiki => name.ends_with(".md"),
        Source::ScriptDoc => name.ends_with(".md") || name.ends_with(".log"),
    }
}

/// The root-relative files the patterns of one source select. Links are never followed and names
/// that start with a dot are never matched, as `glob` does with `dot: false`.
fn list_files(kind: Source, root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((directory, prefix)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_symlink() {
                continue;
            }
            let relative = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if file_type.is_dir() {
                // The game folder holds only two trees the patterns can reach.
                if kind == Source::GameDoc && prefix.is_empty() && !["documentation", "common"].contains(&name.to_lowercase().as_str()) {
                    continue;
                }
                stack.push((entry.path(), relative));
            } else if file_type.is_file() && matches_patterns(kind, &relative.to_lowercase()) {
                found.push(relative);
            }
        }
    }
    found
}

fn is_wiki_meta_file(kind: Source, name: &str) -> bool {
    kind == Source::Wiki && WIKI_META_FILES.contains(&name.rsplit('/').next().unwrap_or(name).to_lowercase().as_str())
}

fn reference_text(bytes: &[u8]) -> Result<String, ToolError> {
    if bytes.len() >= 2 && ((bytes[0] == 0xff && bytes[1] == 0xfe) || (bytes[0] == 0xfe && bytes[1] == 0xff)) {
        let payload = &bytes[2..];
        if !payload.len().is_multiple_of(2) {
            return Err(ToolError::new("REFERENCE_ENCODING_INVALID", "UTF-16 reference text has an incomplete code unit"));
        }
        let units: Vec<u16> = payload
            .chunks_exact(2)
            .map(|pair| if bytes[0] == 0xfe { u16::from_be_bytes([pair[0], pair[1]]) } else { u16::from_le_bytes([pair[0], pair[1]]) })
            .collect();
        return Ok(String::from_utf16_lossy(&units));
    }
    Ok(hoi4_engine::symbol_index::reader::decode(bytes).0.into_owned())
}

// ---------------------------------------------------------------------------------------------
// The caches

struct CachedFile {
    revision: String,
    bytes: u64,
    stamp: String,
    sections: Arc<Vec<Arc<IndexedSection>>>,
}

#[derive(Default)]
struct FileCache {
    map: HashMap<String, CachedFile>,
    order: VecDeque<String>,
    bytes: u64,
}

impl FileCache {
    fn retain(&mut self, key: String, value: CachedFile) {
        if let Some(old) = self.map.remove(&key) {
            self.bytes -= old.bytes;
            self.order.retain(|existing| *existing != key);
        }
        self.bytes += value.bytes;
        self.order.push_back(key.clone());
        self.map.insert(key, value);
        while self.bytes > MAX_TOTAL_BYTES || self.map.len() > 1_024 {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(old) = self.map.remove(&oldest) {
                self.bytes -= old.bytes;
            }
        }
    }
}

static FILES: LazyLock<Mutex<FileCache>> = LazyLock::new(|| Mutex::new(FileCache::default()));
type KeptIndexes = Vec<(String, Arc<RankingIndex>)>;
static INDEXES: LazyLock<Mutex<KeptIndexes>> = LazyLock::new(|| Mutex::new(Vec::new()));

#[derive(Clone, Copy, Default)]
struct Coverage {
    files: usize,
    sections: usize,
    unavailable: bool,
    included: bool,
}

struct Inventory {
    sections: Vec<Arc<IndexedSection>>,
    coverage: HashMap<Source, Coverage>,
    skipped: usize,
}

impl Inventory {
    fn coverage_json(&self) -> Value {
        let mut map = Map::new();
        for source in ALL_SOURCES {
            let item = self.coverage[&source];
            map.insert(
                source.as_str().into(),
                json!({ "files": item.files, "sections": item.sections, "unavailable": item.unavailable, "included": item.included }),
            );
        }
        Value::Object(map)
    }
}

fn file_stamp(metadata: &std::fs::Metadata) -> String {
    let modified = metadata.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |duration| duration.as_nanos());
    format!("{}:{modified}", metadata.len())
}

fn changed() -> ToolError {
    ToolError::new("REFERENCE_SOURCE_CHANGED", "Reference changed while it was being read; retry the request")
}

fn inventory(target: &Target, sources: Option<&[Source]>) -> Result<Inventory, ToolError> {
    let docs_pack_wiki = docs_pack::installed_wiki(target.docs_root.as_deref());
    let mut coverage: HashMap<Source, Coverage> = HashMap::new();
    for source in ALL_SOURCES {
        coverage.insert(source, Coverage { files: 0, sections: 0, unavailable: true, included: sources.is_none_or(|list| list.contains(&source)) });
    }
    let mut sections: Vec<Arc<IndexedSection>> = Vec::new();
    let mut skipped = 0usize;
    let mut bytes = 0u64;
    for root in source_roots(target, docs_pack_wiki.as_deref()) {
        if sources.is_some_and(|list| !list.contains(&root.kind)) {
            continue;
        }
        let Ok(canonical_root) = canonical(&root.root) else {
            coverage.get_mut(&root.kind).expect("coverage").unavailable = true;
            continue;
        };
        if !is_within(&root.authority_root, &canonical_root) {
            return Err(ToolError::new("REFERENCE_ROOT_ESCAPE", "Reference root resolves outside its configured workspace"));
        }
        coverage.get_mut(&root.kind).expect("coverage").unavailable = false;
        let mut names: Vec<String> = list_files(root.kind, &canonical_root).into_iter().filter(|name| !is_wiki_meta_file(root.kind, name)).collect();
        names.sort_by(|a, b| compare_code_units(a, b));
        let mut offset = 0;
        while offset < names.len() {
            if coverage[&root.kind].files >= MAX_FILES || sections.len() >= MAX_SECTIONS {
                skipped += names.len() - offset;
                break;
            }
            let batch = &names[offset..(offset + 8).min(names.len())];
            offset += 8;
            struct Opened {
                canonical_path: PathBuf,
                metadata: std::fs::Metadata,
            }
            let mut opened: Vec<Opened> = Vec::new();
            for name in batch {
                let absolute = canonical_root.join(name);
                let canonical_path = canonical(&absolute)
                    .map_err(|_| ToolError::new("REFERENCE_SOURCE_CHANGED", "Reference path changed while opening it; retry the request"))?;
                if !is_within(&canonical_root, &canonical_path) {
                    skipped += 1;
                    continue;
                }
                let metadata = std::fs::metadata(&canonical_path)
                    .map_err(|_| ToolError::new("REFERENCE_SOURCE_CHANGED", "Reference path changed while opening it; retry the request"))?;
                opened.push(Opened { canonical_path, metadata });
            }
            let mut admitted: Vec<Opened> = Vec::new();
            for source in opened {
                if !source.metadata.is_file()
                    || source.metadata.len() > MAX_FILE_BYTES
                    || bytes + source.metadata.len() > MAX_TOTAL_BYTES
                    || coverage[&root.kind].files >= MAX_FILES
                {
                    skipped += 1;
                    continue;
                }
                bytes += source.metadata.len();
                coverage.get_mut(&root.kind).expect("coverage").files += 1;
                admitted.push(source);
            }
            for source in admitted {
                let key = format!("{}:{}:{}", root.kind.as_str(), canonical_root.display(), source.canonical_path.display());
                let stamp = file_stamp(&source.metadata);
                let known = {
                    let cache = FILES.lock().expect("reference cache");
                    cache.map.get(&key).filter(|known| known.stamp == stamp).map(|known| (known.sections.clone(), known.revision.clone(), known.bytes))
                };
                let sections_of = match known {
                    Some((cached, _, _)) => cached,
                    None => {
                        let content = std::fs::read(&source.canonical_path).map_err(|_| changed())?;
                        if content.len() as u64 != source.metadata.len() {
                            return Err(changed());
                        }
                        let revision = sha256_hex(&content);
                        let previous = {
                            let cache = FILES.lock().expect("reference cache");
                            cache.map.get(&key).filter(|previous| previous.revision == revision).map(|previous| previous.sections.clone())
                        };
                        let built = match previous {
                            Some(existing) => existing,
                            None => Arc::new(sectionize(&root, &canonical_root, &source.canonical_path, &reference_text(&content)?, &revision)),
                        };
                        FILES
                            .lock()
                            .expect("reference cache")
                            .retain(key, CachedFile { revision, bytes: content.len() as u64, stamp, sections: built.clone() });
                        built
                    }
                };
                let room = MAX_SECTIONS.saturating_sub(sections.len());
                let take = sections_of.len().min(room);
                if take < sections_of.len() {
                    skipped += 1;
                }
                sections.extend(sections_of.iter().take(take).cloned());
                coverage.get_mut(&root.kind).expect("coverage").sections += take;
            }
        }
    }
    Ok(Inventory { sections, coverage, skipped })
}

// ---------------------------------------------------------------------------------------------
// Ranking

fn command_cards(sections: &[Arc<IndexedSection>], game_text: &GameText) -> HashMap<usize, HashMap<String, u32>> {
    static COMMAND_HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_]*$").expect("command heading"));
    let commands: HashSet<String> = sections
        .iter()
        .filter(|section| section.source == Source::GameDoc && COMMAND_HEADING.is_match(js_trim(&section.heading)))
        .map(|section| js_trim(&section.heading).to_owned())
        .collect();
    let mut spoken: HashMap<String, HashMap<String, u32>> = HashMap::new();
    for (name, texts) in command_texts(&commands, game_text) {
        let mut card: HashMap<String, u32> = HashMap::new();
        for term in texts.iter().flat_map(|text| text_terms(text)) {
            let entry = card.entry(term).or_insert(0);
            *entry = (*entry + 1).min(3);
        }
        spoken.insert(name, card);
    }
    for (name, card) in phrase_cards() {
        if !commands.contains(name) {
            continue;
        }
        let merged = spoken.entry(name.clone()).or_default();
        for (term, weight) in card {
            *merged.entry(term.clone()).or_insert(0) += weight;
        }
    }
    let mut cards = HashMap::new();
    for (position, section) in sections.iter().enumerate() {
        if section.terms.specialty.is_some() || section.terms.navigation {
            continue;
        }
        if let Some(card) = spoken.get(js_trim(&section.heading)) {
            cards.insert(position, card.clone());
        }
    }
    cards
}

type PhraseCards = HashMap<String, HashMap<String, u32>>;

/// The terms of `command-phrases.json`: plain-word phrasings of each documented command.
fn phrase_cards() -> &'static PhraseCards {
    static CARDS: LazyLock<PhraseCards> = LazyLock::new(|| {
        let file: Value =
            serde_json::from_str(include_str!("../../../../src/hoi4_agent_tools/reference/command-phrases.json")).expect("command-phrases.json is valid JSON");
        let mut cards = HashMap::new();
        for (name, phrases) in file.as_object().into_iter().flatten() {
            let mut card: HashMap<String, u32> = HashMap::new();
            for term in phrases.as_array().into_iter().flatten().filter_map(Value::as_str).flat_map(text_terms) {
                let entry = card.entry(term).or_insert(0);
                *entry = (*entry + PHRASE_WEIGHT).min(3 * PHRASE_WEIGHT);
            }
            cards.insert(name.clone(), card);
        }
        cards
    });
    &CARDS
}

struct Ranked {
    section: Arc<IndexedSection>,
    score: f64,
}

struct Ranking {
    ranked: Vec<Ranked>,
    index: Arc<RankingIndex>,
    plan: crate::ranking::QueryPlan,
}

struct Described {
    excerpt: String,
    match_line: usize,
}

impl Ranking {
    fn describe(&self, entry: &Ranked) -> Described {
        let section = &entry.section;
        let offset = self.index.best_line(&self.plan, &section.lines);
        let summary = if section.source == Source::GameDoc && section.terms.role.is_some() {
            command_summary(&section.lines)
        } else if section.source == Source::Wiki && section.lines.len() == 1 {
            row_summary(&section.lines[0])
        } else {
            None
        };
        Described { excerpt: summary.unwrap_or_else(|| snippet(&section.lines, offset)), match_line: section.start_line + offset }
    }
}

fn ranking_index(sections: &[Arc<IndexedSection>], game_text: &GameText) -> Arc<RankingIndex> {
    let mut parts: Vec<String> = vec![format!("game-text\0{}", game_text.revision)];
    let mut previous: Option<&Arc<IndexedSection>> = None;
    for section in sections {
        if previous.is_none_or(|previous| previous.path != section.path || previous.revision != section.revision) {
            parts.push(format!("{}\0{}\0{}", section.source.as_str(), section.path, section.revision));
        }
        previous = Some(section);
    }
    let key = sha256_hex(parts.join("\n").as_bytes());
    {
        let mut cache = INDEXES.lock().expect("ranking cache");
        if let Some(position) = cache.iter().position(|(existing, _)| *existing == key) {
            let entry = cache.remove(position);
            let index = entry.1.clone();
            cache.push(entry);
            return index;
        }
    }
    let index = Arc::new(RankingIndex::new(sections.iter().map(|section| section.terms.clone()).collect(), command_cards(sections, game_text)));
    let mut cache = INDEXES.lock().expect("ranking cache");
    cache.push((key, index.clone()));
    while cache.len() > 4 {
        cache.remove(0);
    }
    index
}

fn order(left: &Ranked, right: &Ranked) -> std::cmp::Ordering {
    right
        .score
        .partial_cmp(&left.score)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| left.section.source.order().cmp(&right.section.source.order()))
        .then_with(|| compare_code_units(&left.section.path, &right.section.path))
        .then_with(|| left.section.start_line.cmp(&right.section.start_line))
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn rank(sections: &[Arc<IndexedSection>], question: &str, game_text: &GameText) -> Ranking {
    let index = ranking_index(sections, game_text);
    let plan = index.plan(question);
    let mut scored: Vec<Ranked> = Vec::new();
    for (position, section) in sections.iter().enumerate() {
        if let Some(score) = index.score(&plan, position, &section.heading) {
            scored.push(Ranked { section: section.clone(), score: round3(score) });
        }
    }
    scored.sort_by(order);
    // Phrase adjacency is costlier to measure, so it only reorders the leading candidates.
    let leading_count = scored.len().min(PHRASE_CANDIDATES);
    for entry in scored.iter_mut().take(leading_count) {
        entry.score = round3(entry.score + index.phrase_bonus(&plan, &entry.section.lines));
    }
    scored[..leading_count].sort_by(order);
    // An exact table row ranked above the section containing it is the sharper citation.
    let mut rows: HashMap<String, Vec<usize>> = HashMap::new();
    let mut ranked: Vec<Ranked> = Vec::new();
    for entry in scored {
        let section = &entry.section;
        let above = rows.get(&section.path).cloned().unwrap_or_default();
        if section.lines.len() > 1 && above.iter().any(|line| *line > section.start_line && *line < section.end_line + 1) {
            continue;
        }
        if section.lines.len() == 1 {
            rows.entry(section.path.clone()).or_default().push(section.start_line);
        }
        ranked.push(entry);
    }
    // The same command documented in several sources says little new after its first citation.
    let mut named: HashSet<String> = HashSet::new();
    let (mut distinct, mut repeated): (Vec<Ranked>, Vec<Ranked>) = (Vec::new(), Vec::new());
    for entry in ranked {
        let key = entry.section.heading.to_lowercase();
        if named.contains(&key) && entry.score < EXACT_HEADING_SCORE {
            repeated.push(entry);
        } else {
            distinct.push(entry);
        }
        named.insert(key);
    }
    distinct.extend(repeated);
    Ranking { ranked: distinct, index, plan }
}

fn game_text_of(target: &Target) -> GameText {
    read_game_text(target.game_root_or_self().as_deref())
}

// ---------------------------------------------------------------------------------------------
// The tools

fn parse_sources(args: &Map<String, Value>) -> Option<Vec<Source>> {
    args.get("sources").and_then(Value::as_array).map(|list| list.iter().filter_map(Value::as_str).filter_map(Source::parse).collect())
}

fn bounded_metadata(items: &mut Vec<Value>) -> Result<(), ToolError> {
    let size = |items: &Vec<Value>| serde_json::to_string(items).map_or(0, |text| text.len());
    while size(items) > MAX_REFERENCE_METADATA_BYTES && items.len() > 1 {
        items.pop();
    }
    if size(items) > MAX_REFERENCE_METADATA_BYTES {
        return Err(ToolError::new("REFERENCE_RESPONSE_TOO_LARGE", "Reference metadata exceeds the bounded reply"));
    }
    Ok(())
}

/// The documentation-only notes: the answer comes from the game documentation and the docs pack,
/// and a missing wiki names its fix.
fn finish(workspace: &ToolWorkspace, target: &Target, data: Value) -> Map<String, Value> {
    let mut result = envelope(&workspace.id, data.clone());
    let mut diagnostics: Vec<Value> = Vec::new();
    if workspace.id == DOCS_WORKSPACE_ID {
        diagnostics.push(diagnostic(
            "REFERENCE_DOCUMENTATION_ONLY",
            "info",
            "configuration",
            "No mod is selected, so this answer comes from the game documentation and the docs pack only",
        ));
    }
    let wiki = &data["coverage"]["wiki"];
    if wiki["unavailable"] == true && wiki["included"] == true && target.docs_root.is_some() && docs_pack::installed_wiki(target.docs_root.as_deref()).is_none()
    {
        diagnostics.push(diagnostic("REFERENCE_WIKI_UNAVAILABLE", "info", "configuration", &format!("No HOI4 wiki pages were found. {FETCH_DOCS_FIX}")));
    }
    result.insert("diagnostics".into(), Value::Array(diagnostics));
    result
}

/// `/\bhse\b|\bhse_|extender/iu`, with the ASCII word boundary of JavaScript.
fn about_extender(query: &str) -> bool {
    static ABOUT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)hse(?-u:\b)|(?-u:\b)hse_|extender").expect("a valid pattern"));
    ABOUT.is_match(query)
}

pub fn reference_search(request: &ToolRequest) -> ToolOutcome {
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let target = Target::of(workspace);
    let query = arg_str(args, "query").unwrap_or("");
    let limit = arg_u64(args, "limit", 10) as usize;
    let sources = parse_sources(args);
    let inventory = inventory(&target, sources.as_deref())?;
    // The extender's list joins when the words or the mod are about it, so no other search changes.
    let extender =
        sources.as_ref().is_none_or(|sources| sources.contains(&Source::ScriptDoc)) && (about_extender(query) || hse::uses_extender(&target.mod_root));
    let mut sections = inventory.sections.clone();
    if extender {
        sections.extend_from_slice(extender_sections());
    }
    let ranking = rank(&sections, query, &game_text_of(&target));
    let mut results: Vec<Value> = ranking
        .ranked
        .iter()
        .take(limit)
        .map(|entry| {
            let described = ranking.describe(entry);
            let mut hit = entry.section.hit();
            hit.insert("excerpt".into(), json!(described.excerpt));
            hit.insert("score".into(), js_number(entry.score));
            hit.insert("matchLine".into(), json!(described.match_line));
            Value::Object(hit)
        })
        .collect();
    let requested = results.len();
    bounded_metadata(&mut results)?;
    let data = json!({
        "results": results,
        "total": ranking.ranked.len(),
        "omitted": ranking.ranked.len() - results.len(),
        "limitedByBytes": results.len() < requested,
        "coverage": inventory.coverage_json(),
        "skipped": inventory.skipped,
    });
    Ok(finish(workspace, &target, data))
}

pub fn reference_read(request: &ToolRequest) -> ToolOutcome {
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let target = Target::of(workspace);
    let id = arg_str(args, "id").unwrap_or("");
    let revision = arg_str(args, "revision").unwrap_or("");
    // A hit carries a prefix of the section id; a full id is its own prefix.
    let mut source = arg_str(args, "source").and_then(Source::parse);
    if source.is_none() {
        let cache = FILES.lock().expect("reference cache");
        'found: for key in &cache.order {
            if let Some(cached) = cache.map.get(key)
                && let Some(section) = cached.sections.iter().find(|section| section.id.starts_with(id))
            {
                source = Some(section.source);
                break 'found;
            }
        }
    }
    let own: Vec<Arc<IndexedSection>> = extender_sections().iter().filter(|section| section.id.starts_with(id)).cloned().collect();
    let sections = if own.is_empty() {
        let selection = source.map(|source| vec![source]);
        inventory(&target, selection.as_deref())?.sections
    } else {
        own
    };
    let matching: Vec<&Arc<IndexedSection>> = sections.iter().filter(|section| section.id.starts_with(id)).collect();
    let Some(section) = matching.first() else {
        return Err(ToolError::new("REFERENCE_SECTION_UNKNOWN", "Reference section is not in this workspace"));
    };
    if matching.iter().any(|other| other.id != section.id) {
        return Err(ToolError::new("REFERENCE_SECTION_AMBIGUOUS", "More than one section starts with this id; pass the full id"));
    }
    if !section.revision.starts_with(revision) {
        return Err(ToolError::new("REFERENCE_REVISION_STALE", "Reference source changed; search again").with("currentRevision", section.revision.clone()));
    }
    let start_line = args.get("startLine").and_then(Value::as_i64).unwrap_or(section.start_line as i64);
    let start_column = args.get("startColumn").and_then(Value::as_i64).unwrap_or(1);
    let selected =
        read_bounded_json_lines(&section.lines, section.start_line as i64, start_line, start_column, arg_u64(args, "maxLines", 40) as usize, 8_000, 8_192)?;
    let mut data = section.public();
    data.insert("sectionStartLine".into(), json!(section.start_line));
    data.insert("sectionEndLine".into(), json!(section.end_line));
    data.insert("startLine".into(), json!(start_line));
    data.insert("startColumn".into(), json!(start_column));
    data.insert("text".into(), json!(selected.text));
    data.insert("endLine".into(), json!(selected.end_line));
    data.insert("nextLine".into(), json!(selected.next_line));
    data.insert("nextColumn".into(), json!(selected.next_column));
    Ok(finish(workspace, &target, Value::Object(data)))
}

fn surface_names(surface: &str) -> &'static [&'static str] {
    match surface {
        "event" => &["Event modding", "Data structures", "Effects", "Triggers", "Scopes", "On actions", "Localisation"],
        "decision" => &["Decision modding", "Effects", "Triggers", "Scopes", "Localisation"],
        "idea" => &["Idea modding", "Modifiers", "Localisation"],
        "focus" => &["National focus modding", "AI focuses", "Effects", "Triggers", "Localisation"],
        "technology" => &["Technology modding", "Equipment modding", "Modifiers", "Localisation"],
        "gui" => &["Interface modding", "Scripted GUI modding", "Graphical asset modding", "Localisation", "Scopes"],
        "map" => &["Map modding", "State modding", "Strategic region modding", "Bookmark modding", "Localisation"],
        "localisation" => &["Localisation", "Data structures"],
        "ai" => &["AI modding", "AI focuses", "Triggers", "Scopes"],
        _ => &["Data structures", "Triggers", "Effects", "Modifiers", "Scopes"],
    }
}

fn game_doc_names(surface: &str) -> &'static [&'static str] {
    match surface {
        "event" => &["documentation/effects_documentation", "documentation/triggers_documentation", "common/on_actions/_documentation"],
        "decision" => &["common/decisions/_documentation", "documentation/effects_documentation"],
        "idea" => &["documentation/modifiers_documentation"],
        "focus" => &["documentation/effects_documentation", "documentation/triggers_documentation", "common/focus_inlay_windows/documentation"],
        "technology" => &["common/units/equipment/_documentation", "documentation/modifiers_documentation"],
        "gui" => &["common/scripted_guis/_documentation"],
        "map" => &["common/map_modes/documentation", "common/strategic_locations/documentation"],
        "localisation" => &["documentation/loc_formatter_documentation", "documentation/loc_objects_documentation"],
        "ai" => &["common/ai_strategy/_documentation", "documentation/triggers_documentation"],
        _ => &["documentation/script_concept_documentation"],
    }
}

pub fn reference_context(request: &ToolRequest) -> ToolOutcome {
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let target = Target::of(workspace);
    let surface = arg_str(args, "surface").unwrap_or("general");
    let limit = arg_u64(args, "limit", 16) as usize;
    let inventory = inventory(&target, None)?;
    let ranking = arg_str(args, "question").map(|question| rank(&inventory.sections, question, &game_text_of(&target)));
    let ranked: &[Ranked] = ranking.as_ref().map_or(&[], |ranking| &ranking.ranked);
    let mut required: Vec<(String, Arc<IndexedSection>)> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let include = |name: &str, section: Option<&Arc<IndexedSection>>, required: &mut Vec<(String, Arc<IndexedSection>)>, missing: &mut Vec<String>| {
        let Some(section) = section else {
            missing.push(name.to_owned());
            return;
        };
        let matching = ranked.iter().find(|entry| entry.section.path == section.path && entry.section.source == section.source);
        required.push((name.to_owned(), matching.map_or_else(|| section.clone(), |entry| entry.section.clone())));
    };
    let mut seen_names: Vec<&str> = Vec::new();
    for name in surface_names(surface) {
        if seen_names.contains(name) {
            continue;
        }
        seen_names.push(name);
        let section = inventory.sections.iter().find(|entry| entry.source == Source::Wiki && entry.title.to_lowercase() == name.to_lowercase());
        include(name, section, &mut required, &mut missing);
    }
    for name in game_doc_names(surface) {
        let suffix = format!("{name}.md").to_lowercase();
        let section =
            inventory.sections.iter().find(|entry| entry.source == Source::GameDoc && entry.path.replace('\\', "/").to_lowercase().ends_with(&suffix));
        include(name, section, &mut required, &mut missing);
    }
    let question_order: HashMap<&str, usize> = ranked.iter().enumerate().map(|(position, entry)| (entry.section.id.as_str(), position)).collect();
    let by_question = |left: &&(String, Arc<IndexedSection>), right: &&(String, Arc<IndexedSection>)| {
        question_order.get(left.1.id.as_str()).copied().unwrap_or(usize::MAX).cmp(&question_order.get(right.1.id.as_str()).copied().unwrap_or(usize::MAX))
    };
    let mut game: Vec<&(String, Arc<IndexedSection>)> = required.iter().filter(|entry| entry.1.source == Source::GameDoc).collect();
    game.sort_by(by_question);
    let mut wiki: Vec<&(String, Arc<IndexedSection>)> = required.iter().filter(|entry| entry.1.source == Source::Wiki).collect();
    wiki.sort_by(by_question);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut prioritized: Vec<Arc<IndexedSection>> = Vec::new();
    let ordered = game
        .iter()
        .take(1)
        .chain(wiki.iter().take(1))
        .chain(game.iter().skip(1))
        .chain(wiki.iter().skip(1))
        .map(|entry| &entry.1)
        .chain(ranked.iter().take(5).map(|entry| &entry.section));
    for section in ordered {
        if seen.insert(section.id.as_str()) {
            prioritized.push(section.clone());
        }
    }
    let mut selected: Vec<Arc<IndexedSection>> = prioritized.iter().take(limit).cloned().collect();
    let requested_count = selected.len();
    let present_all = |selected: &[Arc<IndexedSection>]| -> Vec<Value> { selected.iter().map(|section| Value::Object(section.hit())).collect() };
    let size = |selected: &[Arc<IndexedSection>]| serde_json::to_string(&present_all(selected)).map_or(0, |text| text.len());
    while size(&selected) > MAX_REFERENCE_METADATA_BYTES && selected.len() > 1 {
        selected.pop();
    }
    if size(&selected) > MAX_REFERENCE_METADATA_BYTES {
        return Err(ToolError::new("REFERENCE_RESPONSE_TOO_LARGE", "Reference metadata exceeds the bounded reply"));
    }
    let sections: Vec<Value> = selected
        .iter()
        .map(|section| {
            let mut hit = section.hit();
            if let (Some(ranking), Some(entry)) = (&ranking, ranked.iter().find(|entry| entry.section.id == section.id)) {
                let described = ranking.describe(entry);
                hit.insert("excerpt".into(), json!(described.excerpt));
                hit.insert("matchLine".into(), json!(described.match_line));
            }
            Value::Object(hit)
        })
        .collect();
    let omitted_sources: Vec<&String> = required
        .iter()
        .filter(|(_, section)| !selected.iter().any(|entry| entry.path == section.path && entry.source == section.source))
        .map(|(name, _)| name)
        .collect();
    let data = json!({
        "surface": surface,
        "sections": sections,
        "omitted": prioritized.len().saturating_sub(selected.len()),
        "limitedByBytes": selected.len() < requested_count,
        "omittedSources": omitted_sources,
        "missing": missing,
        "coverage": inventory.coverage_json(),
        "skipped": inventory.skipped,
        "knownMistakes": active_known_mistakes(Some(surface)),
    });
    Ok(finish(workspace, &target, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.split('\n').map(str::to_owned).collect()
    }

    #[test]
    fn comments_are_blanked_outside_code_and_every_line_is_kept() {
        let source = lines("a <!-- note --> b\n<!-- start\nstill hidden\nend -->\n`<!-- kept -->` text\n```\n<!-- in fence -->\n```");
        let cleaned = without_comments(&source);
        assert_eq!(cleaned.len(), source.len());
        assert_eq!(cleaned[0], "a  b");
        assert_eq!(&cleaned[1..4], ["", "", ""]);
        assert_eq!(cleaned[4], "`<!-- kept -->` text");
        assert_eq!(cleaned[6], "<!-- in fence -->");
    }

    #[test]
    fn a_command_summary_names_the_scope_and_stops_at_examples() {
        let section = lines("## add_idea\n* Supported Scopes: COUNTRY\n```\nAdds an idea to the country\n```\nExample:\nadd_idea = x");
        assert_eq!(command_summary(&section).as_deref(), Some("COUNTRY: Adds an idea to the country"));
        assert_eq!(command_summary(&lines("## x\nExample usage\n")), None);
    }

    #[test]
    fn a_wiki_row_summary_is_its_description_cell() {
        assert_eq!(row_summary("| `add_xp` | amount | add_xp = 5 | Gives <br/> **experience** points |").as_deref(), Some("Gives experience points"));
        assert_eq!(row_summary("| a | b | c | d | short |"), None);
    }

    #[test]
    fn sections_follow_headings_and_one_line_rows() {
        let root = SourceRoot { kind: Source::Wiki, root: PathBuf::from("/w"), authority: "HOI4 wiki (kit)", authority_root: PathBuf::from("/w") };
        let content = "intro\n# Effects\n| name | a | b | c | text |\n| --- | --- |\n| `add_xp` | a | b | c | gives xp points |\n## Triggers\ntext\n";
        let sections = sectionize(&root, Path::new("/w"), Path::new("/w/Effects_page.md"), content, "rev");
        let headings: Vec<&str> = sections.iter().map(|section| section.heading.as_str()).collect();
        assert_eq!(headings, vec!["Effects page", "Effects", "Triggers", "add_xp"]);
        assert_eq!(sections[0].start_line, 1);
        assert_eq!(sections[1].start_line, 2);
        assert_eq!(sections[3].lines.len(), 1);
        assert_eq!(sections[3].id.len(), 64);
    }
}
