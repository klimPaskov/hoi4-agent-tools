//! The one-line edit of a history file shared by the country and order-of-battle writers: set one
//! top-level `key = value`, or add it when the file has none.
//!
//! New in the parallel port (packet T1); adapted from no TypeScript file. It reads with the same
//! reader as every writer of this crate and changes nothing outside the one value or the one new
//! line, so comments, ordering, unknown fields, the newline style and the encoding stay as read.
//!
//! The game reads history keys without regard to ASCII case (`OOB` and `oob` both set the order of
//! battle), so the key is matched that way: the spelling already in the file is kept, a key spelled
//! two ways is a duplicate and refused, and a missing key is added in the caller's spelling. A key
//! that appears only inside a block, such as a dated `1939.1.1 = { ... }` block, is refused rather
//! than shadowed by a new top-level line.

use serde_json::json;

use crate::source::{Block, Decoded, Item, Replacement, Source, Value, WriteResult, apply_replacements, assert_rewrite_safe, fail, line_indent};

/// True for a token the game reads as a bare key: letters, digits, `_`, `.`, `-`, `:` and `@`.
fn key_is_valid(key: &str) -> bool {
    !key.is_empty() && key.len() <= 256 && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b':' | b'@'))
}

/// A dated history block's key, `1939.1.1`.
fn is_date(key: &str) -> bool {
    let parts: Vec<&str> = key.split('.').collect();
    (parts.len() == 3 || parts.len() == 4) && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The lines of every nested assignment of `key` (ASCII case-insensitive), at any depth.
fn nested_lines(block: &Block<'_>, key: &str, out: &mut Vec<u32>) {
    for item in &block.entries {
        match item {
            Item::Assignment(entry) => {
                if let Value::Block(inner) = &entry.value {
                    for nested in inner.assignments() {
                        if nested.key.value.eq_ignore_ascii_case(key) {
                            out.push(nested.key.line);
                        }
                    }
                    nested_lines(inner, key, out);
                }
            }
            Item::Block(inner) => {
                for nested in inner.assignments() {
                    if nested.key.value.eq_ignore_ascii_case(key) {
                        out.push(nested.key.line);
                    }
                }
                nested_lines(inner, key, out);
            }
            Item::Scalar(_) => {}
        }
    }
}

/// The value must read back as exactly one scalar: `key = value` parses into one assignment.
fn check_value(key: &str, value: &str) -> WriteResult<()> {
    let probe = format!("{key} = {value}\n");
    let decoded = Decoded::new(probe.as_bytes());
    let source = Source::new(&decoded, "value");
    let single = matches!(source.document.root.entries.as_slice(), [Item::Assignment(entry)] if matches!(entry.value, Value::Scalar(_)));
    if !single || source.has_blocking() || value.trim().is_empty() || value.contains(['\r', '\n']) {
        return fail(
            "HISTORY_WRITE_VALUE_INVALID",
            format!("{} is not one value; give a number, a word or a quoted string", json!(value)),
            json!({ "key": key, "value": value }),
        );
    }
    Ok(())
}

/// Where a new top-level line goes: the end of the line of the last top-level assignment that is
/// not a dated block, so a trailing comment stays with its line. Answers the offset, the indent of
/// that assignment and `true` when the new text starts with a newline; with no such assignment,
/// offset 0, no indent and `false` (the new text ends with a newline instead).
pub fn top_level_insertion(source: &Source<'_>) -> (usize, String, bool) {
    let bytes = source.bytes();
    let entries = &source.document.root.entries;
    let mut anchor = None;
    for (index, item) in entries.iter().enumerate() {
        let Item::Assignment(entry) = item else { continue };
        if is_date(&entry.key.value) {
            continue;
        }
        // `color = rgb { ... }` is an assignment of `rgb` and a bare block: the block ends it.
        let end = match (&entry.value, entries.get(index + 1)) {
            (Value::Scalar(_), Some(Item::Block(block))) => block.end as usize,
            _ => entry.end() as usize,
        };
        anchor = Some((entry.key.start as usize, end));
    }
    match anchor {
        Some((start, end)) => {
            let line_end = bytes[end..].iter().position(|&b| b == b'\n' || b == b'\r').map_or(bytes.len(), |at| end + at);
            (line_end, line_indent(bytes, start), true)
        }
        None => (0, String::new(), false),
    }
}

/// Sets the top-level `key = value` of a history file, or adds it after the last top-level
/// assignment that is not a dated block (indent and newline matched to the file). `text` is the
/// decoded file; the replacements index its bytes.
///
/// Refuses a source with syntax errors, a key spelled more than once at the top level (in any
/// ASCII case), a key whose top-level value is a block, a key found only inside a block, and a value
/// that is not one scalar.
pub fn set_top_level_scalar(text: &str, key: &str, value: &str) -> WriteResult<Vec<Replacement>> {
    if !key_is_valid(key) {
        return fail("HISTORY_WRITE_KEY_INVALID", format!("{} is not a history key", json!(key)), json!({ "key": key }));
    }
    check_value(key, value)?;
    let decoded = Decoded::new(text.as_bytes());
    let source = Source::new(&decoded, "history");
    assert_rewrite_safe(&source)?;
    let root = &source.document.root;
    let found: Vec<_> = root.assignments().filter(|entry| entry.key.value.eq_ignore_ascii_case(key)).collect();
    if found.len() > 1 {
        return fail(
            "HISTORY_WRITE_KEY_DUPLICATE",
            format!(
                "{key} is set {} times at the top level of the file; the game reads the key in any case, so the file has no single line to change",
                found.len()
            ),
            json!({
                "key": key,
                "lines": found.iter().map(|e| e.key.line).collect::<Vec<_>>(),
                "spellings": found.iter().map(|e| e.key.value.to_string()).collect::<Vec<_>>(),
            }),
        );
    }
    let replacement = if let Some(entry) = found.first() {
        let operator = &text[entry.operator.0 as usize..entry.operator.1 as usize];
        let Value::Scalar(current) = &entry.value else {
            return fail(
                "HISTORY_WRITE_KEY_NOT_SCALAR",
                format!("{} holds a block, not one value", entry.key.value),
                json!({ "key": entry.key.value.to_string(), "line": entry.key.line }),
            );
        };
        if operator != "=" {
            return fail(
                "HISTORY_WRITE_KEY_NOT_SCALAR",
                format!("{} is compared with {operator}, not assigned", entry.key.value),
                json!({ "key": entry.key.value.to_string(), "line": entry.key.line }),
            );
        }
        Replacement {
            start: current.start as usize,
            end: current.end as usize,
            text: value.to_string(),
            description: format!("set {} = {value}", entry.key.value),
        }
    } else {
        let mut nested = Vec::new();
        nested_lines(root, key, &mut nested);
        if !nested.is_empty() {
            nested.sort_unstable();
            return fail(
                "HISTORY_WRITE_KEY_IN_BLOCK",
                format!("{key} is set only inside a block of the file, so a new top-level line would not replace it"),
                json!({ "key": key, "lines": nested }),
            );
        }
        let (at, indent, prefix) = top_level_insertion(&source);
        let newline = source.newline();
        let text = if prefix { format!("{newline}{indent}{key} = {value}") } else { format!("{key} = {value}{newline}") };
        Replacement { start: at, end: at, text, description: format!("add {key} = {value}") }
    };
    // The result must read back cleanly with the one value in place.
    let (after, _) = apply_replacements(&source, std::slice::from_ref(&replacement))?;
    let after_decoded = Decoded::new(after.as_bytes());
    let written = Source::new(&after_decoded, "history");
    let matches: Vec<_> = written.document.root.assignments().filter(|entry| entry.key.value.eq_ignore_ascii_case(key)).collect();
    if written.has_blocking() || matches.len() != 1 {
        return fail("HISTORY_WRITE_RESULT_INVALID", format!("Setting {key} would not leave the file with one {key} line"), json!({ "key": key }));
    }
    Ok(vec![replacement])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, key: &str, value: &str) -> String {
        let replacements = set_top_level_scalar(text, key, value).unwrap();
        let decoded = Decoded::new(text.as_bytes());
        let source = Source::new(&decoded, "h.txt");
        apply_replacements(&source, &replacements).unwrap().0
    }

    fn code(text: &str, key: &str, value: &str) -> String {
        set_top_level_scalar(text, key, value).err().map_or("NO_ERROR".into(), |e| e.code)
    }

    #[test]
    fn updates_a_key_in_the_files_own_spelling() {
        let text = "capital = 5\nOOB = \"ONE_1936\" # start\nset_stability = 0.5\n";
        assert_eq!(apply(text, "oob", "\"ONE_new\""), "capital = 5\nOOB = \"ONE_new\" # start\nset_stability = 0.5\n");
        assert_eq!(apply(text, "capital", "7"), "capital = 7\nOOB = \"ONE_1936\" # start\nset_stability = 0.5\n");
    }

    #[test]
    fn refuses_a_key_spelled_twice() {
        let error = set_top_level_scalar("oob = a\nOOB = b\n", "oob", "c").unwrap_err();
        assert_eq!(error.code, "HISTORY_WRITE_KEY_DUPLICATE");
        assert_eq!(error.details["lines"], json!([1, 2]));
        assert_eq!(error.details["spellings"], json!(["oob", "OOB"]));
        assert_eq!(code("capital = 1\ncapital = 2\n", "capital", "3"), "HISTORY_WRITE_KEY_DUPLICATE");
    }

    #[test]
    fn inserts_a_missing_key_in_the_callers_spelling_before_dated_blocks() {
        let text = "capital = 5 # home\r\n\r\nset_politics = {\r\n\truling_party = neutrality\r\n}\r\n1939.1.1 = {\r\n\tadd_ideas = x\r\n}\r\n";
        assert_eq!(
            apply(text, "oob", "\"ONE_1936\""),
            "capital = 5 # home\r\n\r\nset_politics = {\r\n\truling_party = neutrality\r\n}\r\noob = \"ONE_1936\"\r\n1939.1.1 = {\r\n\tadd_ideas = x\r\n}\r\n"
        );
        assert_eq!(apply("", "capital", "3"), "capital = 3\n");
        assert_eq!(apply("# only a comment", "capital", "3"), "capital = 3\n# only a comment");
        assert_eq!(apply("capital = 5", "oob", "x"), "capital = 5\noob = x");
        assert_eq!(apply("\tcapital = 5\n", "oob", "x"), "\tcapital = 5\n\toob = x\n");
    }

    #[test]
    fn keeps_the_encoding_and_every_other_byte() {
        let text = "\u{FEFF}capital = 5\n# Ünïcode comment\n";
        let decoded = Decoded::new("\u{FEFF}capital = 5\n# Ünïcode comment\n".as_bytes());
        let source = Source::new(&decoded, "h.txt");
        let replacements = set_top_level_scalar(source.text(), "capital", "9").unwrap();
        let (_, bytes) = apply_replacements(&source, &replacements).unwrap();
        assert_eq!(bytes, text.replace("= 5", "= 9").as_bytes());
    }

    #[test]
    fn refuses_what_it_cannot_place() {
        assert_eq!(code("1939.1.1 = { oob = a }\n", "OOB", "b"), "HISTORY_WRITE_KEY_IN_BLOCK");
        assert_eq!(code("set_politics = { ruling_party = x }\n", "set_politics", "y"), "HISTORY_WRITE_KEY_NOT_SCALAR");
        assert_eq!(code("capital > 5\n", "capital", "6"), "HISTORY_WRITE_KEY_NOT_SCALAR");
        assert_eq!(code("capital = {\n", "capital", "6"), "SOURCE_UNSAFE_REWRITE");
        assert_eq!(code("capital = 5\n", "capital", "{ 6 }"), "HISTORY_WRITE_VALUE_INVALID");
        assert_eq!(code("capital = 5\n", "capital", "6 7"), "HISTORY_WRITE_VALUE_INVALID");
        assert_eq!(code("capital = 5\n", "capital", ""), "HISTORY_WRITE_VALUE_INVALID");
        assert_eq!(code("capital = 5\n", "bad key", "6"), "HISTORY_WRITE_KEY_INVALID");
    }
}
