//! Bounded line reads: source text bounded by lines and by UTF-8 bytes, with a continuation.
//!
//! Adapted from `src/hoi4_agent_tools/reference/lines.ts` (`readBoundedLines`,
//! `readBoundedJsonLines`). Columns count UTF-16 code units, as in the TypeScript reply.

use crate::util::ToolError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedLineRead {
    pub text: String,
    pub end_line: i64,
    pub next_line: Option<i64>,
    pub next_column: Option<i64>,
}

fn outside() -> ToolError {
    ToolError::new("REFERENCE_POSITION_OUTSIDE_SECTION", "Requested position is outside the selected section")
}

/// Preserves source text while bounding one reply by lines and UTF-8 bytes.
pub fn read_bounded_lines(
    lines: &[String],
    first_line: i64,
    start_line: i64,
    start_column: i64,
    max_lines: usize,
    max_bytes: usize,
) -> Result<BoundedLineRead, ToolError> {
    let mut line_index = start_line - first_line;
    let mut column_index = start_column - 1;
    if line_index < 0 || line_index as usize >= lines.len() {
        return Err(outside());
    }
    let first_units: Vec<u16> = lines[line_index as usize].encode_utf16().collect();
    if column_index < 0 || column_index as usize > first_units.len() {
        return Err(outside());
    }
    if column_index > 0 {
        let before = first_units[column_index as usize - 1];
        let at = first_units.get(column_index as usize).copied().unwrap_or(0);
        if (0xD800..=0xDBFF).contains(&before) && (0xDC00..=0xDFFF).contains(&at) {
            return Err(ToolError::new("REFERENCE_POSITION_OUTSIDE_SECTION", "Requested column splits a Unicode character"));
        }
    }
    let mut selected: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    let mut end_line = start_line;
    while (line_index as usize) < lines.len() && selected.len() < max_lines {
        let units: Vec<u16> = lines[line_index as usize].encode_utf16().collect();
        let remainder = String::from_utf16_lossy(&units[(column_index as usize).min(units.len())..]);
        let remainder_len: usize = remainder.chars().map(char::len_utf16).sum();
        let separator = usize::from(!selected.is_empty());
        let allowance = max_bytes as i64 - bytes as i64 - separator as i64;
        if allowance <= 0 {
            break;
        }
        let allowance = allowance as usize;
        let mut consumed = 0usize;
        let mut used = 0usize;
        let mut taken = String::new();
        for character in remainder.chars() {
            let character_bytes = character.len_utf8();
            if used + character_bytes > allowance {
                break;
            }
            consumed += character.len_utf16();
            used += character_bytes;
            taken.push(character);
        }
        if consumed == 0 && remainder_len > 0 {
            break;
        }
        selected.push(taken);
        bytes += separator + used;
        end_line = first_line + line_index;
        if consumed < remainder_len {
            column_index += consumed as i64;
            break;
        }
        line_index += 1;
        column_index = 0;
    }
    let more = (line_index as usize) < lines.len();
    Ok(BoundedLineRead {
        text: selected.join("\n"),
        end_line,
        next_line: more.then_some(first_line + line_index),
        next_column: more.then_some(column_index + 1),
    })
}

/// Preserves continuation while bounding JSON escaping as well as raw UTF-8 text.
pub fn read_bounded_json_lines(
    lines: &[String],
    first_line: i64,
    start_line: i64,
    start_column: i64,
    max_lines: usize,
    max_bytes: usize,
    max_json_bytes: usize,
) -> Result<BoundedLineRead, ToolError> {
    let mut budget = max_bytes;
    loop {
        let result = read_bounded_lines(lines, first_line, start_line, start_column, max_lines, budget)?;
        let json = serde_json::to_string(&result.text).map_or(0, |text| text.len());
        if json <= max_json_bytes {
            return Ok(result);
        }
        budget = (budget / 2).max(4);
        if budget == 4 && max_json_bytes < 26 {
            return Err(ToolError::new("INTERNAL_ERROR", "JSON text budget cannot retain a source character"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.split('\n').map(str::to_owned).collect()
    }

    #[test]
    fn reads_lines_and_continues_after_the_line_bound() {
        let source = lines("one\ntwo\nthree");
        let read = read_bounded_lines(&source, 10, 10, 1, 2, 1000).unwrap();
        assert_eq!(read.text, "one\ntwo");
        assert_eq!(read.end_line, 11);
        assert_eq!((read.next_line, read.next_column), (Some(12), Some(1)));
        let rest = read_bounded_lines(&source, 10, 12, 1, 5, 1000).unwrap();
        assert_eq!(rest.text, "three");
        assert_eq!(rest.next_line, None);
    }

    #[test]
    fn a_byte_bound_cuts_inside_a_line_and_continues_at_the_next_column() {
        let source = lines("abcdefghij");
        let read = read_bounded_lines(&source, 1, 1, 1, 5, 4).unwrap();
        assert_eq!(read.text, "abcd");
        assert_eq!((read.next_line, read.next_column), (Some(1), Some(5)));
    }

    #[test]
    fn refuses_a_position_outside_the_section_and_a_column_that_splits_a_character() {
        let source = lines("a\u{1F600}b");
        assert_eq!(read_bounded_lines(&source, 1, 3, 1, 5, 100).unwrap_err().code, "REFERENCE_POSITION_OUTSIDE_SECTION");
        assert_eq!(read_bounded_lines(&source, 1, 1, 3, 5, 100).unwrap_err().message, "Requested column splits a Unicode character");
    }
}
