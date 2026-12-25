//! Source documents a map write edits: Clausewitz scripts and line tables, decoded with the
//! TypeScript rules and encoded back in the encoding they were read in.
//!
//! Ported from `src/hoi4_agent_tools/core/source/encoding.ts` (`decodeSource`, `encodeSource`,
//! `assertSourceEncodingPreserved`), `core/source/rewrite.ts` (`applyReplacements`),
//! `core/source/parser.ts` (`assertRewriteSafe`) and `map/model.ts` (`parseTextDocument`,
//! `encodeTextDocument`), and `applyTextRanges` and `lineIndent` of `map/operations.ts`, commit
//! `b55a8aad`.
//!
//! A script edit works on the decoded text in UTF-8 byte offsets, the offsets of the engine
//! reader's nodes. A line-table edit works on the UTF-16 offsets of [`TextDocument`]. Both give
//! the same text as the TypeScript string slices, because each replacement starts and ends at a
//! node or line boundary.

use hoi4_core::files::ScannedFile;
use hoi4_engine::symbol_index::reader;
use serde_json::json;

use crate::model::MapError;
use crate::parse::script::with_script;
use crate::parse::text::{TextDocument, parse_text_document};

/// `SourceEncoding`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    Windows1252,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "utf8",
            Encoding::Utf8Bom => "utf8-bom",
            Encoding::Windows1252 => "windows-1252",
        }
    }
}

/// The encoding `decodeSource` reads `bytes` in.
pub fn detect_encoding(bytes: &[u8]) -> Encoding {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Encoding::Utf8Bom
    } else if std::str::from_utf8(bytes).is_ok() {
        Encoding::Utf8
    } else {
        Encoding::Windows1252
    }
}

/// `detectNewline`.
pub fn detect_newline(text: &str) -> &'static str {
    let crlf = text.find("\r\n");
    let lf = text.find('\n');
    let cr = text.find('\r');
    match (crlf, lf, cr) {
        (Some(c), l, _) if l.is_none_or(|l| c <= l) => "\r\n",
        (_, Some(_), _) => "\n",
        (_, _, Some(_)) => "\r",
        _ => "\n",
    }
}

/// `assertSourceEncodingPreserved`: refuses a Windows-1252 file that holds one of the five bytes
/// the encoding leaves undefined, because writing it back would change them.
pub fn assert_encoding_preserved(bytes: &[u8], path: &str) -> Result<(), MapError> {
    if detect_encoding(bytes) != Encoding::Windows1252 {
        return Ok(());
    }
    let Some(loss) = reader::windows_1252_loss(bytes) else { return Ok(()) };
    let values: Vec<String> = loss.values.iter().map(|v| format!("0x{v:X}")).collect();
    Err(MapError::new(
        "SOURCE_ENCODING_NOT_ROUND_TRIPPABLE",
        format!(
            "Source is not valid UTF-8 and contains {} byte(s) ({}) that Windows-1252 cannot represent; editing it would silently rewrite them. Convert the file to UTF-8 or replace those bytes, then retry",
            loss.count,
            values.join(", ")
        ),
        json!({ "path": path, "encoding": "windows-1252", "byteCount": loss.count, "byteValues": values, "firstByteOffset": loss.first_offset }),
    ))
}

const WINDOWS_1252_HIGH: [u32; 32] = [
    0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0xFFFD, 0x017D, 0xFFFD, 0xFFFD, 0x2018, 0x2019,
    0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0xFFFD, 0x017E, 0x0178,
];

fn unrepresentable(encoding: Encoding) -> MapError {
    MapError::new(
        "SOURCE_ENCODING_UNREPRESENTABLE",
        "The edit introduces characters that cannot be represented in the source encoding",
        json!({ "encoding": encoding.name() }),
    )
}

/// `encodeSource`.
pub fn encode(text: &str, encoding: Encoding) -> Result<Vec<u8>, MapError> {
    match encoding {
        Encoding::Utf8 => Ok(text.as_bytes().to_vec()),
        Encoding::Utf8Bom => {
            let mut out = vec![0xEF, 0xBB, 0xBF];
            out.extend_from_slice(text.as_bytes());
            Ok(out)
        }
        Encoding::Windows1252 => {
            let mut out = Vec::with_capacity(text.len());
            for c in text.chars() {
                let code = c as u32;
                if code == 0xFFFD {
                    return Err(unrepresentable(encoding));
                }
                if code < 0x80 || (0xA0..=0xFF).contains(&code) {
                    out.push(code as u8);
                } else if let Some(at) = WINDOWS_1252_HIGH.iter().position(|&high| high == code) {
                    out.push(0x80 + at as u8);
                } else {
                    return Err(unrepresentable(encoding));
                }
            }
            Ok(out)
        }
    }
}

/// One replacement of a byte range of a decoded text.
#[derive(Clone, Debug)]
pub struct Replacement {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

impl Replacement {
    pub fn new(start: usize, end: usize, text: impl Into<String>) -> Self {
        Replacement { start, end, text: text.into() }
    }
}

/// The ordered splice of `replacements` into `text`; `code` names the refusal of an overlap.
pub fn splice(text: &str, replacements: &[Replacement], code: &str, message: &str) -> Result<String, MapError> {
    let mut ordered: Vec<&Replacement> = replacements.iter().collect();
    ordered.sort_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
    let mut cursor = 0usize;
    let mut out = String::with_capacity(text.len());
    for replacement in ordered {
        if replacement.start < cursor
            || replacement.end < replacement.start
            || replacement.end > text.len()
            || !text.is_char_boundary(replacement.start)
            || !text.is_char_boundary(replacement.end)
        {
            return Err(MapError::new(code, message, json!({})));
        }
        out.push_str(&text[cursor..replacement.start]);
        out.push_str(&replacement.text);
        cursor = replacement.end;
    }
    out.push_str(&text[cursor..]);
    Ok(out)
}

/// `lineIndent`: the tabs and spaces that start the line holding `offset`, up to it.
pub fn line_indent(text: &str, offset: usize) -> String {
    let bytes = text.as_bytes();
    let probe = offset.saturating_sub(1).min(bytes.len());
    let search = &bytes[..(probe + 1).min(bytes.len())];
    let line_start = search.iter().rposition(|&b| b == b'\n' || b == b'\r').map_or(0, |at| at + 1);
    let line_start = if offset == 0 { 0 } else { line_start };
    bytes[line_start.min(offset)..offset.min(bytes.len())].iter().take_while(|&&b| b == b'\t' || b == b' ').map(|&b| b as char).collect()
}

/// A decoded Clausewitz source a write edits (`SourceDocument`).
pub struct ScriptSource {
    pub path: String,
    pub bytes: Vec<u8>,
    pub text: String,
    pub encoding: Encoding,
    pub newline: &'static str,
    /// Codes of the parser findings that block a rewrite (errors and blockers).
    pub blocking: Vec<String>,
}

impl ScriptSource {
    pub fn of(file: &ScannedFile) -> ScriptSource {
        ScriptSource::from_bytes(&file.bytes, &file.display_path)
    }

    pub fn from_bytes(bytes: &[u8], path: &str) -> ScriptSource {
        let (text, _) = reader::decode(bytes);
        let text = text.into_owned();
        let blocking = with_script(bytes, path, |script| {
            script.diagnostics().into_iter().filter(|d| d.severity.blocks()).map(|d| d.code).collect::<Vec<_>>()
        });
        ScriptSource {
            path: path.to_string(),
            bytes: bytes.to_vec(),
            newline: detect_newline(&text),
            encoding: detect_encoding(bytes),
            text,
            blocking,
        }
    }

    /// `applyReplacements`: the source with `replacements`, in its own encoding. No replacement
    /// keeps the bytes; a source with blocking parser findings is refused.
    pub fn apply(&self, replacements: &[Replacement]) -> Result<Vec<u8>, MapError> {
        if replacements.is_empty() {
            return Ok(self.bytes.clone());
        }
        if !self.blocking.is_empty() {
            return Err(MapError::new(
                "SOURCE_UNSAFE_REWRITE",
                "Source contains syntax errors and cannot be rewritten safely",
                json!({ "path": self.path, "diagnosticCodes": self.blocking }),
            ));
        }
        let text = splice(&self.text, replacements, "SOURCE_REPLACEMENT_OVERLAP", "Replacement ranges overlap or are invalid")?;
        assert_encoding_preserved(&self.bytes, &self.path)?;
        encode(&text, self.encoding)
    }
}

/// A line table a write edits (`TextFileDocument`): its lines in UTF-16 offsets.
pub struct TableSource {
    pub relative_path: String,
    pub display_path: String,
    pub bytes: Vec<u8>,
    pub document: TextDocument,
    pub encoding: Encoding,
    pub newline: &'static str,
}

impl TableSource {
    pub fn of(file: &ScannedFile) -> Result<TableSource, MapError> {
        let document = parse_text_document(&file.bytes, &file.display_path, &file.relative_path)?;
        let (text, _) = reader::decode(&file.bytes);
        Ok(TableSource {
            relative_path: file.relative_path.clone(),
            display_path: file.display_path.clone(),
            bytes: file.bytes.clone(),
            newline: detect_newline(&text),
            encoding: detect_encoding(&file.bytes),
            document,
        })
    }

    pub fn text_len(&self) -> usize {
        self.document.text.len()
    }

    /// The text of line `index` (zero-based).
    pub fn line(&self, index: usize) -> Option<String> {
        self.document.lines.get(index).map(|line| String::from_utf16_lossy(self.document.line_text(line)))
    }

    /// Whether the text before `offset` (UTF-16) ends in a line break (or is empty).
    pub fn ends_with_break(&self, offset: usize) -> bool {
        offset == 0 || matches!(self.document.text.get(offset - 1), Some(0x0A | 0x0D))
    }

    /// `applyTextRanges`: replacements in UTF-16 offsets, encoded back.
    pub fn apply(&self, replacements: &[(usize, usize, String)]) -> Result<Vec<u8>, MapError> {
        let mut ordered: Vec<&(usize, usize, String)> = replacements.iter().collect();
        ordered.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        let text = &self.document.text;
        let mut cursor = 0usize;
        let mut out: Vec<u16> = Vec::with_capacity(text.len());
        for (start, end, value) in ordered {
            if *start < cursor || end < start || *end > text.len() {
                return Err(MapError::new("MAP_TEXT_REPLACEMENT_OVERLAP", "Map text replacements overlap or leave the file bounds", json!({})));
            }
            out.extend_from_slice(&text[cursor..*start]);
            out.extend(value.encode_utf16());
            cursor = *end;
        }
        out.extend_from_slice(&text[cursor..]);
        assert_encoding_preserved(&self.bytes, &self.display_path)?;
        encode(&String::from_utf16_lossy(&out), self.encoding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_windows_1252_and_refuses_what_it_cannot_hold() {
        let bytes = b"name = \"Caf\xe9 \x80\"\n";
        let source = ScriptSource::from_bytes(bytes, "mod:x.txt");
        assert_eq!(source.encoding, Encoding::Windows1252);
        let start = source.text.find("name").unwrap();
        let out = source.apply(&[Replacement::new(start, start + 4, "nom")]).unwrap();
        assert_eq!(out, b"nom = \"Caf\xe9 \x80\"\n");
        assert_eq!(encode("\u{4e00}", Encoding::Windows1252).unwrap_err().code, "SOURCE_ENCODING_UNREPRESENTABLE");
        let lossy = ScriptSource::from_bytes(b"a = \"\x81\"\n", "mod:y.txt");
        assert_eq!(lossy.apply(&[Replacement::new(0, 1, "b")]).unwrap_err().code, "SOURCE_ENCODING_NOT_ROUND_TRIPPABLE");
    }

    #[test]
    fn refuses_a_rewrite_of_a_broken_script_and_keeps_bytes_without_edits() {
        let broken = ScriptSource::from_bytes(b"a = {", "mod:x.txt");
        assert_eq!(broken.apply(&[]).unwrap(), b"a = {");
        assert_eq!(broken.apply(&[Replacement::new(0, 1, "b")]).unwrap_err().code, "SOURCE_UNSAFE_REWRITE");
        let bom = ScriptSource::from_bytes(b"\xef\xbb\xbfa = 1\r\n", "mod:x.txt");
        assert_eq!((bom.encoding, bom.newline), (Encoding::Utf8Bom, "\r\n"));
        assert_eq!(bom.apply(&[Replacement::new(4, 5, "2")]).unwrap(), b"\xef\xbb\xbfa = 2\r\n");
    }

    #[test]
    fn finds_the_indent_of_a_line() {
        let text = "a = {\n\t\tb = 1\n}";
        assert_eq!(line_indent(text, text.find('b').unwrap()), "\t\t");
        assert_eq!(line_indent(text, 0), "");
        assert_eq!(line_indent(text, text.len() - 1), "");
    }
}
