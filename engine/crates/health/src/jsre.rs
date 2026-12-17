//! JavaScript regular expressions on the `regex` crate.
//!
//! New in packet at5-health. The TypeScript code the health tools port uses JavaScript regular
//! expression semantics (`\w`, `\d` and `\b` are ASCII, `.` stops at four line terminators, `\s`
//! is the JavaScript space set). [`compile`] rewrites a JavaScript source into the same match on
//! the `regex` crate. Lookahead and backreferences are not supported and are written by hand where
//! they occur.

use regex::{Regex, RegexBuilder};

const SPACE_RANGES: &str = "\\t-\\r \\u{a0}\\u{1680}\\u{2000}-\\u{200a}\\u{2028}\\u{2029}\\u{202f}\\u{205f}\\u{3000}\\u{feff}";

/// Rewrites the JavaScript pattern `source` for the `regex` crate.
pub fn translate(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len() + 16);
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() => {
                let next = chars[i + 1];
                i += 2;
                match next {
                    'w' => out.push_str(if in_class { "A-Za-z0-9_" } else { "[A-Za-z0-9_]" }),
                    'W' => out.push_str(if in_class { "\\x00-/:-@\\[-^`{-\\x{10ffff}" } else { "[^A-Za-z0-9_]" }),
                    'd' => out.push_str(if in_class { "0-9" } else { "[0-9]" }),
                    'D' => out.push_str(if in_class { "\\x00-/:-\\x{10ffff}" } else { "[^0-9]" }),
                    's' => {
                        if in_class {
                            out.push_str(SPACE_RANGES);
                        } else {
                            out.push('[');
                            out.push_str(SPACE_RANGES);
                            out.push(']');
                        }
                    }
                    'S' => {
                        out.push_str("[^");
                        out.push_str(SPACE_RANGES);
                        out.push(']');
                    }
                    'b' if !in_class => out.push_str("(?-u:\\b)"),
                    'B' if !in_class => out.push_str("(?-u:\\B)"),
                    'u' if i < chars.len() && chars[i] == '{' => {
                        out.push_str("\\x");
                        // `\u{1F600}` is `\x{1F600}` on the regex crate.
                    }
                    _ => {
                        out.push('\\');
                        out.push(next);
                    }
                }
                continue;
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                if chars.get(i + 1) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                // A leading `]` is a literal in the regex crate and an empty class in JavaScript;
                // the patterns of this crate never rely on either.
            }
            '[' if in_class => out.push_str("\\["),
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            '.' if !in_class => out.push_str("[^\\n\\r\\u{2028}\\u{2029}]"),
            '&' | '~' | '-' if in_class && (c != '-') => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

/// Compiles a JavaScript pattern (the `u` flag is always on); `insensitive` is the `i` flag.
pub fn compile(source: &str, insensitive: bool) -> Result<Regex, regex::Error> {
    RegexBuilder::new(&translate(source)).case_insensitive(insensitive).size_limit(32 * 1024 * 1024).build()
}

/// Compiles a pattern written in this crate, which is known to be valid.
pub fn must(source: &str, insensitive: bool) -> Regex {
    match compile(source, insensitive) {
        Ok(regex) => regex,
        Err(error) => panic!("invalid pattern {source}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_classes_are_ascii() {
        let re = must(r"^\w+$", false);
        assert!(re.is_match("abc_1"));
        assert!(!re.is_match("café"));
        let re = must(r"\bword\b", false);
        assert!(re.is_match("a word here"));
        assert!(!re.is_match("sword"));
    }

    #[test]
    fn dot_stops_at_line_terminators_and_space_is_javascript() {
        let re = must(r"^a.b$", false);
        assert!(re.is_match("a-b"));
        assert!(!re.is_match("a\nb"));
        assert!(!re.is_match("a\u{2028}b"));
        let re = must(r"^\s+$", false);
        assert!(re.is_match(" \t\u{feff}"));
        assert!(!re.is_match("\u{85}"));
    }

    #[test]
    fn classes_keep_their_escapes() {
        let re = must(r"[\w .\-/\\]+x", false);
        assert!(re.is_match("a b/c\\d.-x"));
        let re = must(r"^(?<name>[^,\s]+), near line: (?<line>\d+)", false);
        let caps = re.captures("ab, near line: 12").unwrap();
        assert_eq!(&caps["name"], "ab");
        assert_eq!(&caps["line"], "12");
    }
}
