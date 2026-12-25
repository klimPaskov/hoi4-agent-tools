//! Near-miss identifier suggestions.
//!
//! Ported from `src/hoi4_agent_tools/reference/suggestions.ts` (`editDistance`, `nearestNames`),
//! commit `a21e67d8`. Private to this crate: only the not-found answers of the decision service
//! use it.
//!
//! One deliberate approximation: the TypeScript tie-break is `localeCompare(b, 'en')`, the ICU
//! root collation. This module compares the names by the same rules for the characters identifiers
//! use (punctuation before digits before letters, case folded at the first level, lower case
//! before upper case at the third) and falls back to UTF-16 code units. Names of ASCII letters,
//! digits and punctuation order exactly as ICU orders them.

use std::cmp::Ordering;

use hoi4_core::canonical::compare_code_units;

const MAX_DISTANCE: usize = 3;
const MAX_TARGET_UNITS: usize = 128;
const DEFAULT_BUDGET: i64 = 20_000;
const DEFAULT_LIMIT: usize = 5;

/// Levenshtein distance over UTF-16 code units, cut off above three edits: a larger distance is
/// reported as four.
pub(crate) fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.iter().enumerate() {
        let mut next = Vec::with_capacity(b.len() + 1);
        next.push(i + 1);
        for (j, right) in b.iter().enumerate() {
            let value = (next[j] + 1).min(row[j + 1] + 1).min(row[j] + usize::from(left != right));
            next.push(value);
        }
        if next.iter().copied().min().unwrap_or(0) > MAX_DISTANCE {
            return MAX_DISTANCE + 1;
        }
        row = next;
    }
    row[b.len()]
}

/// The first-level weight of a character in the ICU root collation, for the characters of
/// identifiers. Characters outside ASCII sort after every ASCII one, by code point.
fn primary(c: char) -> u32 {
    const PUNCTUATION: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    if let Some(position) = PUNCTUATION.find(c) {
        return 10 + position as u32;
    }
    match c {
        '\t' => 1,
        '\n' => 2,
        '\u{b}' => 3,
        '\u{c}' => 4,
        '\r' => 5,
        ' ' => 6,
        '0'..='9' => 100 + (c as u32 - '0' as u32),
        'a'..='z' => 200 + (c as u32 - 'a' as u32),
        'A'..='Z' => 200 + (c as u32 - 'A' as u32),
        other => 1000 + other as u32,
    }
}

/// `localeCompare(b, 'en')` for identifier-like names.
fn locale_compare(left: &str, right: &str) -> Ordering {
    let by_primary = left.chars().map(primary).cmp(right.chars().map(primary));
    if by_primary != Ordering::Equal {
        return by_primary;
    }
    // Third level: at the first differing case, lower case sorts first.
    for (a, b) in left.chars().zip(right.chars()) {
        if a != b {
            let (a_lower, b_lower) = (a.is_lowercase(), b.is_lowercase());
            if a_lower != b_lower {
                return if a_lower { Ordering::Less } else { Ordering::Greater };
            }
        }
    }
    compare_code_units(left, right)
}

/// The closest candidates within three edits, nearest first. `budget` bounds the number of
/// distance computations, so a very large index cannot make a missed lookup expensive.
pub(crate) fn nearest_names<'a>(target: &str, candidates: impl IntoIterator<Item = &'a str>, limit: Option<usize>, budget: Option<i64>) -> Vec<String> {
    let target_units = target.encode_utf16().count();
    if target_units > MAX_TARGET_UNITS {
        return Vec::new();
    }
    let mut budget = budget.unwrap_or(DEFAULT_BUDGET);
    let mut scored: Vec<(&str, usize)> = Vec::new();
    for candidate in candidates {
        if candidate == target || candidate.encode_utf16().count().abs_diff(target_units) > MAX_DISTANCE {
            continue;
        }
        let spent = budget;
        budget -= 1;
        if spent <= 0 {
            break;
        }
        let distance = edit_distance(target, candidate);
        if distance <= MAX_DISTANCE {
            scored.push((candidate, distance));
        }
    }
    scored.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| locale_compare(a.0, b.0)));
    scored.into_iter().take(limit.unwrap_or(DEFAULT_LIMIT)).map(|(candidate, _)| candidate.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_by_distance_bounds_work_and_skips_distant_or_oversized_names() {
        assert_eq!(nearest_names("add_politcal_power", ["add_political_power", "add_power", "x"], None, None), ["add_political_power"]);
        assert_eq!(nearest_names("abcd", ["abce", "abxe", "abcde", "zzzz"], Some(2), None), ["abcde", "abce"]);
        assert_eq!(nearest_names("abcd", ["abce", "abcf"], None, Some(1)), ["abce"]);
        let long = "a".repeat(129);
        assert!(nearest_names(&long, [long.as_str()], None, None).is_empty());
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("abcdefgh", "zyxwvuts"), 4);
    }

    #[test]
    fn the_target_itself_and_far_lengths_are_never_suggested() {
        assert!(nearest_names("fund", ["fund"], None, None).is_empty());
        assert!(nearest_names("fund", ["fund_the_whole_plan"], None, None).is_empty());
        assert_eq!(nearest_names("fnd", ["fund", "found"], None, None), ["fund", "found"]);
    }

    #[test]
    fn equal_distances_sort_like_the_en_collation() {
        // Lower case before upper case, digits before letters, underscore before both.
        assert_eq!(nearest_names("ab", ["aB", "ab1", "a_", "aa"], None, None), ["a_", "aa", "aB", "ab1"]);
        assert_eq!(locale_compare("a_", "a1"), Ordering::Less);
        assert_eq!(locale_compare("a1", "aa"), Ordering::Less);
        assert_eq!(locale_compare("ab", "aB"), Ordering::Less);
        assert_eq!(locale_compare("aB", "ac"), Ordering::Less);
        assert_eq!(locale_compare("abcde", "abce"), Ordering::Less);
    }
}
