//! The unified diff of a changed localisation document.
//!
//! Ported from `src/hoi4_agent_tools/localisation/write-diff.ts`.

use super::format::{LocDocument, LocEncoding};

const CONTEXT: usize = 2;
const NO_NEWLINE: &str = "\\ No newline at end of file";
/// A byte order mark has no glyph, so a diff shows it as a marker on the first line.
const BOM_MARK: &str = "[BOM]";

struct Row {
    kind: char,
    text: String,
    no_eol: bool,
    old: usize,
    new: usize,
}

/// The diff of a document against the file as it was read. Edits only replace a line in place or
/// insert lines, so each line carries what it was and the diff needs no search. Context is two
/// lines. `budget_bytes` cuts the diff at a line boundary and says how many lines it omitted.
pub fn document_diff(document: &LocDocument, path: &str, budget_bytes: usize) -> (String, bool) {
    let created = document.encoding == LocEncoding::New;
    let bom_changed = created || document.target != document.encoding;
    let mut rows: Vec<Row> = Vec::new();
    let (mut old, mut new) = (0, 0);
    for (index, line) in document.lines.iter().enumerate() {
        let mark = if index == 0 && bom_changed { BOM_MARK } else { "" };
        new += 1;
        let marked = || format!("{mark}{}", line.content);
        let Some((content, eol)) = &line.original else {
            rows.push(Row { kind: '+', text: marked(), no_eol: line.eol.is_empty(), old, new });
            continue;
        };
        old += 1;
        if !line.changed() && mark.is_empty() {
            rows.push(Row { kind: ' ', text: line.content.clone(), no_eol: line.eol.is_empty(), old, new });
            continue;
        }
        rows.push(Row { kind: '-', text: content.clone(), no_eol: eol.is_empty(), old, new });
        rows.push(Row { kind: '+', text: marked(), no_eol: line.eol.is_empty(), old, new });
    }

    let mut output = if created {
        vec!["--- /dev/null".to_owned(), format!("+++ b/{path}")]
    } else {
        let was = match document.encoding {
            LocEncoding::Utf16Le | LocEncoding::Utf16Be => format!(" ({})", document.encoding.name()),
            _ => String::new(),
        };
        let now = if document.target == document.encoding { "" } else { " (utf-8 with BOM)" };
        vec![format!("--- a/{path}{was}"), format!("+++ b/{path}{now}")]
    };
    let changed: Vec<usize> = rows.iter().enumerate().filter(|(_, row)| row.kind != ' ').map(|(index, _)| index).collect();
    let mut bytes = output.join("\n").encode_utf16().count();
    let mut truncated = false;
    let mut omitted = 0;
    let mut cursor = 0;
    let mut at = 0;
    while at < changed.len() {
        let mut last = changed[at];
        let mut next = at + 1;
        while next < changed.len() && changed[next] - last <= CONTEXT * 2 + 1 {
            last = changed[next];
            next += 1;
        }
        let start = cursor.max(changed[at].saturating_sub(CONTEXT));
        let end = (rows.len() - 1).min(last + CONTEXT);
        let slice = &rows[start..=end];
        let old_count = slice.iter().filter(|row| row.kind != '+').count();
        let new_count = slice.iter().filter(|row| row.kind != '-').count();
        let old_start = slice.iter().find(|row| row.kind != '+').map_or(rows[start].old, |row| row.old);
        let new_start = slice.iter().find(|row| row.kind != '-').map_or(rows[start].new, |row| row.new);
        let mut lines = vec![format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@")];
        for row in slice {
            lines.push(format!("{}{}", row.kind, row.text));
            if row.no_eol {
                lines.push(NO_NEWLINE.to_owned());
            }
        }
        let count = lines.len();
        for (offset, line) in lines.into_iter().enumerate() {
            bytes += line.len() + 1;
            if bytes > budget_bytes {
                omitted += count - offset;
                truncated = true;
                break;
            }
            output.push(line);
        }
        if truncated {
            omitted += changed.len() - next;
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
