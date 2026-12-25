//! The localisation file format, read and written line by line so that every byte a change does
//! not touch stays as it was (newline style, indent, comments, the final newline).
//!
//! Ported from `src/hoi4_agent_tools/localisation/write-format.ts`. Rules checked against the kit
//! wiki page `localisation.md` (1.19.4.1) and the installed game's English files: UTF-8 with a byte
//! order mark; the first line is `l_<language>:`; an entry is ` key: "text"` or ` key:0 "text"`
//! with one leading space; a key has only letters, digits, `_`, `.` and `-`; a value is one line
//! between ASCII quotes and `\"` is a quote inside it.
//!
//! One difference from the TypeScript reader: a UTF-16 file with an unpaired surrogate is not
//! decoded (its encoding counts as unclear), because a Rust string cannot hold it.

use std::collections::BTreeMap;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocEncoding {
    Utf8Bom,
    Utf8,
    Utf16Le,
    Utf16Be,
    /// A file that does not exist yet.
    New,
}

impl LocEncoding {
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8Bom => "utf8-bom",
            Self::Utf8 => "utf8",
            Self::Utf16Le => "utf16le",
            Self::Utf16Be => "utf16be",
            Self::New => "new",
        }
    }
}

/// One line of a file. `original` is the line and its ending as read, or `None` for an inserted line.
#[derive(Clone, Debug)]
pub struct LocLine {
    pub content: String,
    pub eol: String,
    pub original: Option<(String, String)>,
}

impl LocLine {
    pub fn changed(&self) -> bool {
        self.original.as_ref().is_none_or(|(content, eol)| *content != self.content || *eol != self.eol)
    }
}

#[derive(Clone, Debug)]
pub struct LocDocument {
    /// The encoding the file had when it was read.
    pub encoding: LocEncoding,
    /// The encoding it is written in.
    pub target: LocEncoding,
    pub lines: Vec<LocLine>,
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| unit([pair[0], pair[1]])).collect();
    String::from_utf16(&units).ok()
}

pub fn decode(bytes: &[u8]) -> Option<LocDocument> {
    let (encoding, text) = if let Some(rest) = bytes.strip_prefix(UTF8_BOM) {
        (LocEncoding::Utf8Bom, std::str::from_utf8(rest).ok()?.to_owned())
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        (LocEncoding::Utf16Le, utf16(rest, u16::from_le_bytes)?)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        (LocEncoding::Utf16Be, utf16(rest, u16::from_be_bytes)?)
    } else {
        (LocEncoding::Utf8, std::str::from_utf8(bytes).ok()?.to_owned())
    };
    let mut lines = Vec::new();
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let at = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let (content, after) = rest.split_at(at);
        let width = if after.starts_with("\r\n") { 2 } else { after.len().min(1) };
        let (eol, next) = after.split_at(width);
        lines.push(LocLine { content: content.to_owned(), eol: eol.to_owned(), original: Some((content.to_owned(), eol.to_owned())) });
        rest = next;
    }
    Some(LocDocument { encoding, target: encoding, lines })
}

/// A file that does not exist yet: UTF-8 with a BOM, LF, no lines.
pub fn new_document() -> LocDocument {
    LocDocument { encoding: LocEncoding::New, target: LocEncoding::Utf8Bom, lines: Vec::new() }
}

pub fn encode(document: &LocDocument) -> Vec<u8> {
    let text: String = document.lines.iter().flat_map(|line| [line.content.as_str(), line.eol.as_str()]).collect();
    match document.target {
        LocEncoding::Utf8Bom | LocEncoding::New => [UTF8_BOM, text.as_bytes()].concat(),
        LocEncoding::Utf8 => text.into_bytes(),
        LocEncoding::Utf16Le => [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect(),
        LocEncoding::Utf16Be => [0xFE, 0xFF].into_iter().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect(),
    }
}

/// The newline most lines end with; LF when the file has none or the counts tie.
pub fn dominant_newline(document: &LocDocument) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for line in document.lines.iter().filter(|line| !line.eol.is_empty()) {
        *counts.entry(line.eol.as_str()).or_default() += 1;
    }
    let mut best = ("\n", 0);
    for (eol, count) in counts {
        if count > best.1 {
            best = (eol, count);
        }
    }
    best.0.to_owned()
}

pub fn document_changed(document: &LocDocument) -> bool {
    document.encoding == LocEncoding::New || document.target != document.encoding || document.lines.iter().any(LocLine::changed)
}

// ---------------------------------------------------------------------------------------------
// Lines

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocEntry {
    /// Everything before the opening quote: indent, key, version and the gap.
    pub prefix: String,
    pub indent: String,
    pub key: String,
    pub version: String,
    /// The raw text between the quotes, escapes as written.
    pub value: String,
    /// Everything after the closing quote: spaces and a trailing comment.
    pub tail: String,
}

/// An entry-shaped line whose value is not a well-formed quoted string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokenLine {
    pub prefix: String,
    pub key: String,
    pub rest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineKind {
    Blank,
    Header(String),
    Entry(LocEntry),
    Broken(BrokenLine),
    Other,
}

/// Blanks, then nothing or a comment (`[ \t]*(?:#.*)?`, where `.` stops at a Unicode line separator).
fn blank_or_comment(text: &str) -> bool {
    let rest = text.trim_start_matches([' ', '\t']);
    rest.is_empty() || (rest.starts_with('#') && !rest.contains(['\u{2028}', '\u{2029}']))
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// Splits off the longest prefix of characters that pass.
fn take(text: &str, pass: impl Fn(char) -> bool) -> (&str, &str) {
    text.split_at(text.find(|c| !pass(c)).unwrap_or(text.len()))
}

fn header_language(content: &str) -> Option<&str> {
    let rest = content.trim_start_matches([' ', '\t']).strip_prefix("l_")?;
    let (language, after) = take(rest, |c| c.is_ascii_lowercase() || c == '_');
    let after = after.strip_prefix(':')?;
    (!language.is_empty() && blank_or_comment(after)).then_some(language)
}

/// Byte index of the closing quote of `rest`, which starts with a quote.
fn closing_quote(rest: &str) -> Option<usize> {
    let mut chars = rest.char_indices().skip(1);
    while let Some((index, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == '"' && blank_or_comment(&rest[index + 1..]) {
            return Some(index);
        }
    }
    None
}

pub fn classify_line(content: &str) -> LineKind {
    if blank_or_comment(content) {
        return LineKind::Blank;
    }
    if let Some(language) = header_language(content) {
        return LineKind::Header(language.to_owned());
    }
    let (indent, after_indent) = take(content, |c| c == ' ' || c == '\t');
    let (key, after_key) = take(after_indent, is_key_char);
    let Some(after_colon) = after_key.strip_prefix(':') else { return LineKind::Other };
    if key.is_empty() || content.contains(['\u{2028}', '\u{2029}']) {
        return LineKind::Other;
    }
    let (version, after_version) = take(after_colon, |c| c.is_ascii_digit());
    let (gap, rest) = take(after_version, |c| c == ' ' || c == '\t');
    let prefix = format!("{indent}{key}:{version}{gap}");
    if rest.starts_with('"')
        && let Some(close) = closing_quote(rest)
    {
        return LineKind::Entry(LocEntry {
            prefix,
            indent: indent.to_owned(),
            key: key.to_owned(),
            version: version.to_owned(),
            value: rest[1..close].to_owned(),
            tail: rest[close + 1..].to_owned(),
        });
    }
    LineKind::Broken(BrokenLine { prefix, key: key.to_owned(), rest: rest.to_owned() })
}

/// A value as it is written between the quotes: a bare quote becomes `\"`.
pub fn escape_text(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                result.push(c);
                result.extend(chars.next());
            }
            '"' => result.push_str("\\\""),
            _ => result.push(c),
        }
    }
    result
}

/// True when the text ends in a backslash that would escape the closing quote.
pub fn ends_with_lone_backslash(text: &str) -> bool {
    (text.len() - text.trim_end_matches('\\').len()) % 2 == 1
}

pub struct EntryStyle {
    pub indent: String,
    pub version: String,
}

pub fn format_entry_line(style: &EntryStyle, key: &str, raw_value: &str) -> String {
    format!("{}{key}:{} \"{raw_value}\"", style.indent, style.version)
}

/// New files use what most game files use: one leading space and no version number. On the
/// installed 1.19.4.1 English files 116,765 entry lines are ` key: "text"` and 2,067 are
/// ` key:0 "text"`; all 208 files use LF.
pub fn new_file_style() -> EntryStyle {
    EntryStyle { indent: " ".to_owned(), version: String::new() }
}

pub fn detect_style(document: &LocDocument) -> EntryStyle {
    let mut indent = None;
    let mut versions: BTreeMap<String, usize> = BTreeMap::new();
    let mut entries = 0;
    for line in &document.lines {
        let LineKind::Entry(entry) = classify_line(&line.content) else { continue };
        entries += 1;
        indent.get_or_insert(entry.indent);
        if !entry.version.is_empty() {
            *versions.entry(entry.version).or_default() += 1;
        }
    }
    let mut version = String::new();
    if versions.values().sum::<usize>() * 2 > entries {
        let mut best = 0;
        for (candidate, count) in versions {
            if count > best {
                version = candidate;
                best = count;
            }
        }
    }
    EntryStyle { indent: indent.unwrap_or_else(|| new_file_style().indent), version }
}

pub struct ScannedEntry {
    pub line_index: usize,
    /// The language of the `l_<language>:` header above the line; `None` before any header.
    pub language: Option<String>,
    pub entry: LocEntry,
}

pub struct ScannedDocument {
    pub entries: Vec<ScannedEntry>,
    /// Line index and language of each header.
    pub headers: Vec<(usize, String)>,
}

pub fn scan_document(document: &LocDocument) -> ScannedDocument {
    let mut scanned = ScannedDocument { entries: Vec::new(), headers: Vec::new() };
    let mut language: Option<String> = None;
    for (line_index, line) in document.lines.iter().enumerate() {
        match classify_line(&line.content) {
            LineKind::Header(found) => {
                scanned.headers.push((line_index, found.clone()));
                language = Some(found);
            }
            LineKind::Entry(entry) => scanned.entries.push(ScannedEntry { line_index, language: language.clone(), entry }),
            _ => {}
        }
    }
    scanned
}

/// Adds entry lines to the section of `language`: after its last entry, or after its header, or
/// (when the file has no such header) under a new header at the end. Returns the 1-based line
/// numbers of the new entry lines. The file's newline style is kept, and a file that had no final
/// newline still has none after the last line.
pub fn append_entries(document: &mut LocDocument, language: &str, lines: &[String]) -> Vec<usize> {
    if lines.is_empty() {
        return Vec::new();
    }
    let newline = dominant_newline(document);
    let scanned = scan_document(document);
    let header = scanned.headers.iter().position(|(_, found)| found == language);
    let mut added: Vec<String> = lines.to_vec();
    let insert_at = match header {
        None => {
            added.insert(0, format!("l_{language}:"));
            document.lines.len()
        }
        Some(position) => {
            let start = scanned.headers[position].0;
            let end = scanned.headers.get(position + 1).map_or(document.lines.len(), |(index, _)| *index);
            let last = scanned.entries.iter().rfind(|entry| entry.line_index > start && entry.line_index < end);
            last.map_or(start, |entry| entry.line_index) + 1
        }
    };
    let at_end = insert_at == document.lines.len();
    let previous = insert_at.checked_sub(1).and_then(|index| document.lines.get_mut(index));
    let mut keep_no_final_newline = false;
    if at_end && let Some(previous) = previous.filter(|line| line.eol.is_empty()) {
        previous.eol.clone_from(&newline);
        keep_no_final_newline = true;
    }
    let count = added.len();
    let inserted = added.into_iter().enumerate().map(|(index, content)| LocLine {
        content,
        eol: if index + 1 == count && keep_no_final_newline { String::new() } else { newline.clone() },
        original: None,
    });
    document.lines.splice(insert_at..insert_at, inserted);
    let first = insert_at + usize::from(header.is_none());
    (0..lines.len()).map(|index| first + index + 1).collect()
}

// ---------------------------------------------------------------------------------------------
// Quote repair

fn is_typographic(c: char) -> bool {
    matches!(c, '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}')
}

fn is_quote(c: char) -> bool {
    c == '"' || is_typographic(c)
}

/// The white space of JavaScript's `trimEnd`.
fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}'
}

/// Where a trailing comment starts: a blank, `#`, then a blank or the end.
fn comment_start(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let blank = |b: &u8| matches!(b, b' ' | b'\t');
    (0..bytes.len()).find(|&i| blank(&bytes[i]) && bytes.get(i + 1) == Some(&b'#') && bytes.get(i + 2).is_none_or(blank))
}

/// Repairs a broken value only where the intent is unambiguous: a missing closing quote gets one
/// at the end of the value (before a trailing comment), and typographic quotes that delimit the
/// value become ASCII quotes. Everything else is refused with the reason, never guessed.
pub fn repair_value(line: &BrokenLine, next_content: Option<&str>) -> Result<String, &'static str> {
    let BrokenLine { prefix, rest, .. } = line;
    let Some(first) = rest.chars().next() else { return Err("the entry has no value") };
    if !is_quote(first) {
        return Err("the value does not start with a quote");
    }
    // Closing candidates: a quote character after which only blanks or a comment follow.
    let mut candidates: Vec<(usize, char)> = Vec::new();
    let mut ascii_quote_inside = false;
    let mut chars = rest.char_indices().skip(1);
    while let Some((index, c)) = chars.next() {
        if c == '\\' {
            chars.next();
            continue;
        }
        ascii_quote_inside |= c == '"';
        if is_quote(c) && blank_or_comment(&rest[index + c.len_utf8()..]) {
            candidates.push((index, c));
        }
    }
    if first != '"' || candidates.iter().any(|&(_, c)| c != '"') {
        if let [(close, quote)] = candidates[..] {
            let inner = &rest[first.len_utf8()..close];
            // A plain opening quote with a typographic closing one is clear only when no other
            // typographic quote sits inside.
            if !(first == '"' && inner.chars().any(is_typographic)) {
                return Ok(format!("{prefix}\"{inner}\"{}", &rest[close + quote.len_utf8()..]));
            }
        }
        return Err(if candidates.is_empty() { "typographic quotes without a clear closing quote" } else { "more than one possible closing quote" });
    }
    // An ASCII opening quote with no closing quote. Another quote inside makes it unclear.
    if ascii_quote_inside {
        return Err("the value has a quote that is not at its end");
    }
    if let Some(next) = next_content {
        let starts_entry = match classify_line(next) {
            LineKind::Blank | LineKind::Header(_) | LineKind::Entry(_) => true,
            LineKind::Broken(broken) => broken.rest.chars().next().is_none_or(is_quote),
            LineKind::Other => false,
        };
        if !starts_entry {
            return Err("the value may continue on the next line");
        }
    }
    let (value, after) = rest.split_at(comment_start(rest).unwrap_or(rest.len()));
    let trimmed = value.trim_end_matches(is_js_space);
    if ends_with_lone_backslash(trimmed) {
        return Err("the value ends with a backslash that escapes the quote");
    }
    Ok(format!("{prefix}{trimmed}\"{}{after}", &value[trimmed.len()..]))
}
