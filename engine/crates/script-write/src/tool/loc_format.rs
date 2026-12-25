//! The localisation file format, read and written line by line so that every byte a change does
//! not touch stays as it was (newline style, indent, comments, the final newline).
//!
//! Ported from `src/hoi4_agent_tools/localisation/write-format.ts` and `write-diff.ts`, commit
//! `b55a8aad`. The TypeScript regular expressions are written out as small scanners, with the same
//! results, including that `.` does not match U+2028 and U+2029.

use std::collections::BTreeMap;

const UTF8_BOM: [u8; 3] = [0xef, 0xbb, 0xbf];
const TYPOGRAPHIC_QUOTES: [char; 4] = ['\u{201c}', '\u{201d}', '\u{201e}', '\u{201f}'];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocEncoding {
    Utf8Bom,
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl LocEncoding {
    pub fn is_utf16(self) -> bool {
        matches!(self, LocEncoding::Utf16Le | LocEncoding::Utf16Be)
    }

    /// The name of the TypeScript `LocEncoding`, used in diff headers.
    pub fn name(self) -> &'static str {
        match self {
            LocEncoding::Utf8Bom => "utf8-bom",
            LocEncoding::Utf8 => "utf8",
            LocEncoding::Utf16Le => "utf16le",
            LocEncoding::Utf16Be => "utf16be",
        }
    }
}

/// One line of a file. `orig` is its index in the file as read, or none for an inserted line.
#[derive(Clone, Debug)]
pub struct LocLine {
    pub content: String,
    pub eol: String,
    pub orig: Option<usize>,
    pub orig_content: String,
    pub orig_eol: String,
}

#[derive(Clone, Debug)]
pub struct LocDocument {
    /// The encoding the file had when it was read; none for a file that does not exist yet.
    pub encoding: Option<LocEncoding>,
    /// The encoding it is written in.
    pub target: LocEncoding,
    pub lines: Vec<LocLine>,
}

pub fn decode_loc_bytes(bytes: &[u8]) -> Option<LocDocument> {
    let (encoding, text) = if bytes.starts_with(&UTF8_BOM) {
        (LocEncoding::Utf8Bom, std::str::from_utf8(&bytes[3..]).ok()?.to_owned())
    } else if bytes.starts_with(&[0xff, 0xfe]) {
        if bytes.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        (LocEncoding::Utf16Le, String::from_utf16_lossy(&units))
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        if bytes.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect();
        (LocEncoding::Utf16Be, String::from_utf16_lossy(&units))
    } else {
        (LocEncoding::Utf8, std::str::from_utf8(bytes).ok()?.to_owned())
    };
    let mut lines: Vec<LocLine> = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let eol = match ch {
            '\n' => "\n",
            '\r' => {
                if matches!(chars.peek(), Some((_, '\n'))) {
                    chars.next();
                    "\r\n"
                } else {
                    "\r"
                }
            }
            _ => continue,
        };
        let content = text[start..at].to_owned();
        let orig = lines.len();
        lines.push(LocLine { content: content.clone(), eol: eol.to_owned(), orig: Some(orig), orig_content: content, orig_eol: eol.to_owned() });
        start = at + eol.len();
    }
    if start < text.len() {
        let content = text[start..].to_owned();
        let orig = lines.len();
        lines.push(LocLine { content: content.clone(), eol: String::new(), orig: Some(orig), orig_content: content, orig_eol: String::new() });
    }
    Some(LocDocument { encoding: Some(encoding), target: encoding, lines })
}

/// A file that does not exist yet: UTF-8 with a BOM, LF, no lines.
pub fn new_loc_document() -> LocDocument {
    LocDocument { encoding: None, target: LocEncoding::Utf8Bom, lines: Vec::new() }
}

pub fn encode_loc_document(document: &LocDocument) -> Vec<u8> {
    let text: String = document.lines.iter().map(|line| format!("{}{}", line.content, line.eol)).collect();
    match document.target {
        LocEncoding::Utf8Bom => [UTF8_BOM.as_slice(), text.as_bytes()].concat(),
        LocEncoding::Utf8 => text.into_bytes(),
        LocEncoding::Utf16Le => {
            let mut out = vec![0xff, 0xfe];
            out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            out
        }
        LocEncoding::Utf16Be => {
            let mut out = vec![0xfe, 0xff];
            out.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
            out
        }
    }
}

/// The newline most lines end with; LF when the file has none or the counts tie.
pub fn dominant_newline(document: &LocDocument) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for line in &document.lines {
        if !line.eol.is_empty() {
            *counts.entry(line.eol.as_str()).or_default() += 1;
        }
    }
    let mut best = "\n";
    let mut best_count = 0;
    for (eol, count) in counts {
        if count > best_count {
            best = eol;
            best_count = count;
        }
    }
    best.to_owned()
}

pub fn document_changed(document: &LocDocument) -> bool {
    document.encoding.is_none()
        || Some(document.target) != document.encoding
        || document.lines.iter().any(|line| line.orig.is_none() || line.content != line.orig_content || line.eol != line.orig_eol)
}

// ---------------------------------------------------------------------------------------------
// Lines

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug)]
pub struct BrokenLine {
    pub prefix: String,
    pub key: String,
    pub rest: String,
}

#[derive(Clone, Debug)]
pub enum LineKind {
    Blank,
    Header(String),
    Entry(LocEntry),
    /// An entry-shaped line whose value is not a well-formed quoted string.
    Broken(BrokenLine),
    Other,
}

/// `.` of a JavaScript pattern matches everything but these.
fn plain(text: &str) -> bool {
    !text.contains(['\n', '\r', '\u{2028}', '\u{2029}'])
}

fn trim_blank(text: &str) -> &str {
    text.trim_start_matches([' ', '\t'])
}

/// `^[ \t]*(?:#.*)?$` on the remainder.
fn tail_ok(text: &str) -> bool {
    let rest = trim_blank(text);
    rest.is_empty() || (rest.starts_with('#') && plain(rest))
}

fn is_key_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-')
}

/// Index of the closing quote of `rest`, which starts with `"`.
fn find_closing_quote(rest: &str) -> Option<usize> {
    let mut chars = rest.char_indices().skip(1);
    while let Some((at, ch)) = chars.next() {
        if ch == '\\' {
            chars.next();
            continue;
        }
        if ch == '"' && tail_ok(&rest[at + 1..]) {
            return Some(at);
        }
    }
    None
}

pub fn classify_line(content: &str) -> LineKind {
    if tail_ok(content) {
        return LineKind::Blank;
    }
    // `^[ \t]*l_([a-z_]+):[ \t]*(?:#.*)?$`
    let trimmed = trim_blank(content);
    if let Some(after) = trimmed.strip_prefix("l_") {
        let language: String = after.chars().take_while(|ch| ch.is_ascii_lowercase() || *ch == '_').collect();
        if !language.is_empty()
            && let Some(rest) = after[language.len()..].strip_prefix(':')
            && tail_ok(rest)
        {
            return LineKind::Header(language);
        }
    }
    // `^([ \t]*)([A-Za-z0-9_.-]+):(\d*)([ \t]*)(.*)$`
    if !plain(content) {
        return LineKind::Other;
    }
    let indent_length = content.len() - trimmed.len();
    let indent = &content[..indent_length];
    let key: String = trimmed.chars().take_while(|ch| is_key_char(*ch)).collect();
    if key.is_empty() {
        return LineKind::Other;
    }
    let Some(after_key) = trimmed[key.len()..].strip_prefix(':') else { return LineKind::Other };
    let version: String = after_key.chars().take_while(char::is_ascii_digit).collect();
    let after_version = &after_key[version.len()..];
    let rest_start = trim_blank(after_version);
    let gap = &after_version[..after_version.len() - rest_start.len()];
    let prefix = format!("{indent}{key}:{version}{gap}");
    if rest_start.starts_with('"')
        && let Some(close) = find_closing_quote(rest_start)
    {
        return LineKind::Entry(LocEntry {
            prefix,
            indent: indent.to_owned(),
            key,
            version,
            value: rest_start[1..close].to_owned(),
            tail: rest_start[close + 1..].to_owned(),
        });
    }
    LineKind::Broken(BrokenLine { prefix, key, rest: rest_start.to_owned() })
}

/// A value as it is written between the quotes: a bare `"` becomes `\"`.
pub fn escape_loc_text(text: &str) -> String {
    let mut result = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek().is_some() {
            result.push(ch);
            result.push(chars.next().unwrap_or_default());
        } else if ch == '"' {
            result.push_str("\\\"");
        } else {
            result.push(ch);
        }
    }
    result
}

/// True when the text ends in a backslash that would escape the closing quote.
pub fn ends_with_lone_backslash(text: &str) -> bool {
    text.chars().rev().take_while(|ch| *ch == '\\').count() % 2 == 1
}

#[derive(Clone, Debug)]
pub struct EntryStyle {
    pub indent: String,
    pub version: String,
}

pub fn format_entry_line(style: &EntryStyle, key: &str, raw_value: &str) -> String {
    format!("{}{key}:{} \"{raw_value}\"", style.indent, style.version)
}

/// New files use what most game files use: one leading space and no version number.
pub fn new_file_style() -> EntryStyle {
    EntryStyle { indent: " ".to_owned(), version: String::new() }
}

pub fn detect_style(document: &LocDocument) -> EntryStyle {
    let mut indent: Option<String> = None;
    let mut versions: BTreeMap<String, usize> = BTreeMap::new();
    let mut entries = 0;
    for line in &document.lines {
        let LineKind::Entry(entry) = classify_line(&line.content) else { continue };
        entries += 1;
        if indent.is_none() {
            indent = Some(entry.indent.clone());
        }
        if !entry.version.is_empty() {
            *versions.entry(entry.version).or_default() += 1;
        }
    }
    let mut version = String::new();
    let with_version: usize = versions.values().sum();
    if with_version * 2 > entries {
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
    /// The language of the `l_<language>:` header above the line; none before any header.
    pub language: Option<String>,
    pub entry: LocEntry,
}

pub struct ScannedDocument {
    pub entries: Vec<ScannedEntry>,
    pub headers: Vec<(usize, String)>,
}

pub fn scan_document(document: &LocDocument) -> ScannedDocument {
    let mut entries = Vec::new();
    let mut headers = Vec::new();
    let mut language: Option<String> = None;
    for (line_index, line) in document.lines.iter().enumerate() {
        match classify_line(&line.content) {
            LineKind::Header(name) => {
                language = Some(name.clone());
                headers.push((line_index, name));
            }
            LineKind::Entry(entry) => entries.push(ScannedEntry { line_index, language: language.clone(), entry }),
            _ => {}
        }
    }
    ScannedDocument { entries, headers }
}

/// Add entry lines to the section of `language`: after its last entry, or after its header, or
/// (when the file has no such header) under a new header at the end. Returns the 1-based line
/// numbers of the new entry lines.
pub fn append_entries(document: &mut LocDocument, language: &str, lines: &[String]) -> Vec<usize> {
    if lines.is_empty() {
        return Vec::new();
    }
    let newline = dominant_newline(document);
    let scanned = scan_document(document);
    let header_index = scanned.headers.iter().position(|(_, name)| name == language);
    let mut added: Vec<String> = lines.to_vec();
    let insert_at;
    match header_index {
        None => {
            added.insert(0, format!("l_{language}:"));
            insert_at = document.lines.len();
        }
        Some(position) => {
            let header_line = scanned.headers[position].0;
            let next_header = scanned.headers.get(position + 1).map_or(document.lines.len(), |(line, _)| *line);
            let last = scanned.entries.iter().filter(|entry| entry.line_index > header_line && entry.line_index < next_header).last();
            insert_at = last.map_or(header_line, |entry| entry.line_index) + 1;
        }
    }
    let at_end = insert_at == document.lines.len();
    let keep_no_final_newline = at_end && insert_at > 0 && document.lines[insert_at - 1].eol.is_empty();
    if keep_no_final_newline {
        document.lines[insert_at - 1].eol = newline.clone();
    }
    let count = added.len();
    let inserted: Vec<LocLine> = added
        .into_iter()
        .enumerate()
        .map(|(index, content)| LocLine {
            content,
            eol: if index == count - 1 && keep_no_final_newline { String::new() } else { newline.clone() },
            orig: None,
            orig_content: String::new(),
            orig_eol: String::new(),
        })
        .collect();
    document.lines.splice(insert_at..insert_at, inserted);
    let first = insert_at + usize::from(header_index.is_none());
    (0..lines.len()).map(|index| first + index + 1).collect()
}

// ---------------------------------------------------------------------------------------------
// Quote repair

pub enum QuoteRepair {
    Fixed(String),
    Unclear(&'static str),
}

fn has_typographic_quote(text: &str) -> bool {
    text.chars().any(|ch| TYPOGRAPHIC_QUOTES.contains(&ch))
}

fn is_quote(ch: char) -> bool {
    ch == '"' || TYPOGRAPHIC_QUOTES.contains(&ch)
}

/// `[ \t]#(?=[ \t]|$)`: where a trailing comment starts.
fn comment_start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(1))
        .find(|&at| matches!(bytes[at], b' ' | b'\t') && bytes[at + 1] == b'#' && (at + 2 == bytes.len() || matches!(bytes[at + 2], b' ' | b'\t')))
}

/// Repair a broken value only where the intent is unambiguous: a missing closing quote gets one at
/// the end of the value (before a trailing comment), and typographic quotes that delimit the value
/// become ASCII quotes. Everything else is reported, never guessed.
pub fn repair_value(line: &BrokenLine, next_content: Option<&str>) -> QuoteRepair {
    let prefix = &line.prefix;
    let rest = line.rest.as_str();
    let Some(first) = rest.chars().next() else { return QuoteRepair::Unclear("the entry has no value") };
    if !is_quote(first) {
        return QuoteRepair::Unclear("the value does not start with a quote");
    }
    let mut candidates: Vec<usize> = Vec::new();
    let mut chars = rest.char_indices().skip(1);
    while let Some((at, ch)) = chars.next() {
        if ch == '\\' {
            chars.next();
            continue;
        }
        if is_quote(ch) && tail_ok(&rest[at + ch.len_utf8()..]) {
            candidates.push(at);
        }
    }
    let typographic = first != '"' || candidates.iter().any(|at| !rest[*at..].starts_with('"'));
    if typographic {
        if candidates.len() == 1 {
            let close = candidates[0];
            let inner = &rest[first.len_utf8()..close];
            let mixed = first == '"' && has_typographic_quote(inner);
            if !mixed {
                let after = &rest[close + rest[close..].chars().next().map_or(1, char::len_utf8)..];
                return QuoteRepair::Fixed(format!("{prefix}\"{inner}\"{after}"));
            }
        }
        return QuoteRepair::Unclear(if candidates.is_empty() {
            "typographic quotes without a clear closing quote"
        } else {
            "more than one possible closing quote"
        });
    }
    // An ASCII opening quote with no closing quote. Another quote inside makes it unclear.
    let mut chars = rest.chars().skip(1);
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            chars.next();
        } else if ch == '"' {
            return QuoteRepair::Unclear("the value has a quote that is not at its end");
        }
    }
    if let Some(next) = next_content {
        let starts_entry = match classify_line(next) {
            LineKind::Blank | LineKind::Header(_) | LineKind::Entry(_) => true,
            LineKind::Broken(broken) => broken.rest.is_empty() || broken.rest.chars().next().is_some_and(is_quote),
            LineKind::Other => false,
        };
        if !starts_entry {
            return QuoteRepair::Unclear("the value may continue on the next line");
        }
    }
    let comment = comment_start(rest);
    let value_part = comment.map_or(rest, |at| &rest[..at]);
    let after = comment.map_or("", |at| &rest[at..]);
    let trimmed = value_part.trim_end();
    if ends_with_lone_backslash(trimmed) {
        return QuoteRepair::Unclear("the value ends with a backslash that escapes the quote");
    }
    QuoteRepair::Fixed(format!("{prefix}{trimmed}\"{}{after}", &value_part[trimmed.len()..]))
}

// ---------------------------------------------------------------------------------------------
// Diff

const CONTEXT: usize = 2;
const NO_NEWLINE: &str = "\\ No newline at end of file";
/// A byte order mark has no glyph, so a diff shows it as a marker on the first line.
const BOM_MARK: &str = "[BOM]";

struct Row {
    kind: char,
    text: String,
    no_eol: bool,
}

/// The unified diff of a document against the file as it was read, cut to `budget_bytes` at a line
/// boundary with a count of the omitted lines.
pub fn document_diff(document: &LocDocument, relative_path: &str, budget_bytes: usize) -> (String, bool) {
    let created = document.encoding.is_none();
    let bom_changed = created || Some(document.target) != document.encoding;
    let mut rows: Vec<Row> = Vec::new();
    let mut old_numbers: Vec<usize> = Vec::new();
    let mut new_numbers: Vec<usize> = Vec::new();
    let mut old_number = 0;
    let mut new_number = 0;
    for (index, line) in document.lines.iter().enumerate() {
        let mark = if index == 0 && bom_changed { BOM_MARK } else { "" };
        new_number += 1;
        if line.orig.is_none() {
            rows.push(Row { kind: '+', text: format!("{mark}{}", line.content), no_eol: line.eol.is_empty() });
            old_numbers.push(old_number);
            new_numbers.push(new_number);
            continue;
        }
        old_number += 1;
        let changed = line.content != line.orig_content || line.eol != line.orig_eol || !mark.is_empty();
        if !changed {
            rows.push(Row { kind: ' ', text: line.content.clone(), no_eol: line.eol.is_empty() });
            old_numbers.push(old_number);
            new_numbers.push(new_number);
            continue;
        }
        rows.push(Row { kind: '-', text: line.orig_content.clone(), no_eol: line.orig_eol.is_empty() });
        old_numbers.push(old_number);
        new_numbers.push(new_number);
        rows.push(Row { kind: '+', text: format!("{mark}{}", line.content), no_eol: line.eol.is_empty() });
        old_numbers.push(old_number);
        new_numbers.push(new_number);
    }
    let header: Vec<String> = if created {
        vec!["--- /dev/null".to_owned(), format!("+++ b/{relative_path}")]
    } else {
        let encoding = document.encoding.unwrap_or(document.target);
        vec![
            format!("--- a/{relative_path}{}", if encoding.is_utf16() { format!(" ({})", encoding.name()) } else { String::new() }),
            format!("+++ b/{relative_path}{}", if document.target != encoding { " (utf-8 with BOM)" } else { "" }),
        ]
    };
    let changed_at: Vec<usize> = rows.iter().enumerate().filter(|(_, row)| row.kind != ' ').map(|(index, _)| index).collect();
    let mut output: Vec<String> = header.clone();
    let mut bytes = header.join("\n").encode_utf16().count();
    let mut truncated = false;
    let mut omitted = 0;
    let mut cursor = 0;
    let mut at = 0;
    while at < changed_at.len() {
        let mut last = changed_at[at];
        let mut next = at + 1;
        while next < changed_at.len() && changed_at[next] - last <= CONTEXT * 2 + 1 {
            last = changed_at[next];
            next += 1;
        }
        let start = cursor.max(changed_at[at].saturating_sub(CONTEXT));
        let end = (rows.len() - 1).min(last + CONTEXT);
        let slice = &rows[start..=end];
        let old_count = slice.iter().filter(|row| row.kind != '+').count();
        let new_count = slice.iter().filter(|row| row.kind != '-').count();
        let first_old = slice.iter().position(|row| row.kind != '+').unwrap_or(0);
        let first_new = slice.iter().position(|row| row.kind != '-').unwrap_or(0);
        let old_start = if old_count == 0 { old_numbers[start] } else { old_numbers[start + first_old] };
        let new_start = if new_count == 0 { new_numbers[start] } else { new_numbers[start + first_new] };
        let mut lines = vec![format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@")];
        for row in slice {
            lines.push(format!("{}{}", row.kind, row.text));
            if row.no_eol {
                lines.push(NO_NEWLINE.to_owned());
            }
        }
        let total = lines.len();
        for (offset, line) in lines.into_iter().enumerate() {
            bytes += line.len() + 1;
            if bytes > budget_bytes {
                omitted += total - offset;
                truncated = true;
                break;
            }
            output.push(line);
        }
        if truncated {
            omitted += changed_at.len() - next;
            break;
        }
        cursor = end + 1;
        at = next;
    }
    if truncated {
        output.push(format!("... diff truncated, about {omitted} more lines"));
    }
    (output.join("\n"), truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(text: &str) -> LocDocument {
        let mut bytes = UTF8_BOM.to_vec();
        bytes.extend(text.as_bytes());
        decode_loc_bytes(&bytes).unwrap()
    }

    #[test]
    fn classifies_the_lines_of_a_file() {
        assert!(matches!(classify_line("  # note"), LineKind::Blank));
        assert!(matches!(classify_line("l_english:"), LineKind::Header(name) if name == "english"));
        match classify_line(" KEY:0 \"text\" # tail") {
            LineKind::Entry(entry) => {
                assert_eq!((entry.key.as_str(), entry.version.as_str(), entry.value.as_str(), entry.tail.as_str()), ("KEY", "0", "text", " # tail"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(classify_line(" KEY: \"open"), LineKind::Broken(_)));
        assert!(matches!(classify_line("{ not a line }"), LineKind::Other));
    }

    #[test]
    fn appends_after_the_last_entry_and_keeps_a_missing_final_newline() {
        let mut doc = document("l_english:\n A: \"a\"\n B: \"b\"");
        let numbers = append_entries(&mut doc, "english", &[" C: \"c\"".to_owned()]);
        assert_eq!(numbers, vec![4]);
        let text = String::from_utf8(encode_loc_document(&doc)[3..].to_vec()).unwrap();
        assert_eq!(text, "l_english:\n A: \"a\"\n B: \"b\"\n C: \"c\"");
    }

    #[test]
    fn repairs_a_missing_closing_quote() {
        let LineKind::Broken(line) = classify_line(" A: \"open # note") else { panic!() };
        match repair_value(&line, None) {
            QuoteRepair::Fixed(content) => assert_eq!(content, " A: \"open\" # note"),
            QuoteRepair::Unclear(reason) => panic!("{reason}"),
        }
    }

    #[test]
    fn escapes_a_bare_quote_and_spots_a_lone_backslash() {
        assert_eq!(escape_loc_text("say \"hi\" \\n"), "say \\\"hi\\\" \\n");
        assert!(ends_with_lone_backslash("a\\"));
        assert!(!ends_with_lone_backslash("a\\\\"));
    }
}
