//! Helpers the five tools share: near-miss names, the English locale order, JavaScript string
//! slicing in UTF-16 units and the `ServiceResult` shell.
//!
//! Adapted from `src/hoi4_agent_tools/reference/suggestions.ts` (`editDistance`, `nearestNames`)
//! and `core/operation-result.ts` (`emptyServiceResult`). New in packet at5-health.

use std::cmp::Ordering;

use serde_json::{Value, json};

const MAX_DISTANCE: usize = 3;

/// Levenshtein distance over UTF-16 code units, cut off above three edits.
pub fn edit_distance(a: &[u16], b: &[u16]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, &x) in a.iter().enumerate() {
        let mut next = Vec::with_capacity(row.len());
        next.push(i + 1);
        for (j, &y) in b.iter().enumerate() {
            let value = (next[j] + 1).min(row[j + 1] + 1).min(row[j] + usize::from(x != y));
            next.push(value);
        }
        if next.iter().copied().min().unwrap_or(0) > MAX_DISTANCE {
            return MAX_DISTANCE + 1;
        }
        row = next;
    }
    row[b.len()]
}

/// The primary weight of one character in the English (root) collation: punctuation, then symbols,
/// then digits, then letters, each in the order ICU lists them.
fn primary(c: char) -> (u32, u32) {
    const PUNCTUATION: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    if let Some(pos) = PUNCTUATION.chars().position(|p| p == c) {
        return (1, pos as u32);
    }
    if c.is_whitespace() {
        return (0, c as u32);
    }
    if c.is_ascii_digit() {
        return (3, c as u32);
    }
    if c.is_alphabetic() {
        let lower = c.to_lowercase().next().unwrap_or(c);
        return (4, lower as u32);
    }
    (2, c as u32)
}

/// `a.localeCompare(b, 'en')` for the identifiers and short names the tools sort: the primary
/// order of every character first, then lower case before upper case.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let by_primary = a.chars().map(primary).cmp(b.chars().map(primary));
    if by_primary != Ordering::Equal {
        return by_primary;
    }
    // Tertiary: at the first character that differs only by case, lower case sorts first.
    for (x, y) in a.chars().zip(b.chars()) {
        if x != y {
            return if x.is_lowercase() && y.is_uppercase() { Ordering::Less } else { Ordering::Greater };
        }
    }
    a.chars().count().cmp(&b.chars().count())
}

/// `nearestNames`: the closest candidates within three edits, nearest first. `budget` bounds the
/// distance computations.
pub fn nearest_names<'a>(target: &str, candidates: impl IntoIterator<Item = &'a str>, limit: usize, budget: usize) -> Vec<String> {
    let target_units: Vec<u16> = target.encode_utf16().collect();
    if target_units.len() > 128 {
        return Vec::new();
    }
    let mut budget = budget as i64;
    let mut scored: Vec<(usize, &str)> = Vec::new();
    for candidate in candidates {
        let units: Vec<u16> = candidate.encode_utf16().collect();
        if candidate == target || units.len().abs_diff(target_units.len()) > MAX_DISTANCE {
            continue;
        }
        budget -= 1;
        if budget < 0 {
            break;
        }
        let distance = edit_distance(&target_units, &units);
        if distance <= MAX_DISTANCE {
            scored.push((distance, candidate));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| locale_compare(a.1, b.1)));
    scored.into_iter().take(limit).map(|(_, name)| name.to_string()).collect()
}

/// `text.slice(0, units)` in UTF-16 code units (a split surrogate pair is kept as a lone
/// surrogate in JavaScript; here it is replaced by U+FFFD).
pub fn slice_units(text: &str, units: usize) -> String {
    if text.len() <= units {
        return text.to_string();
    }
    let encoded: Vec<u16> = text.encode_utf16().collect();
    if encoded.len() <= units {
        return text.to_string();
    }
    String::from_utf16_lossy(&encoded[..units])
}

/// `text.length` in UTF-16 code units.
pub fn length_units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `emptyServiceResult(workspaceId, data)`.
pub fn service_result(workspace_id: &str, data: Value) -> Value {
    json!({
        "status": "ok",
        "code": "OK",
        "workspaceId": workspace_id,
        "filesScanned": [],
        "proposedFiles": [],
        "changedFiles": [],
        "diagnostics": [],
        "artifacts": [],
        "validation": { "passed": true, "checks": [] },
        "blockers": [],
        "data": data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_names_are_nearest_first_then_alphabetical() {
        let found = nearest_names("add_stability", ["add_stabilty", "add_stabilityy", "xxxxxxxxxxxxx", "add_stability"], 5, 100);
        assert_eq!(found, ["add_stabilityy", "add_stabilty"]);
    }

    #[test]
    fn locale_order_puts_underscore_before_digits_before_letters() {
        assert_eq!(locale_compare("a_b", "a1"), Ordering::Less);
        assert_eq!(locale_compare("a1", "ab"), Ordering::Less);
        assert_eq!(locale_compare("ab", "AB"), Ordering::Less);
        assert_eq!(locale_compare("ab", "ac"), Ordering::Less);
    }

    #[test]
    fn edit_distance_cuts_off_above_three() {
        let d = |a: &str, b: &str| edit_distance(&a.encode_utf16().collect::<Vec<_>>(), &b.encode_utf16().collect::<Vec<_>>());
        assert_eq!(d("kitten", "sitting"), 3);
        assert_eq!(d("abcdefgh", "xyzxyzxy"), 4);
    }
}
