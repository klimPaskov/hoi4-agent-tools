//! Source glob patterns: validation, matching and the walk of one root.
//!
//! Ported from this repository's `src/hoi4_agent_tools/core/file-glob.ts` (`validatePatterns`,
//! `iterateFiles`) at commit `b55a8aad`, and from the matching rules of the npm packages it calls:
//! `glob` 11 (`hasMagic`, `Ignore`, the walk with `dot: false`, `follow: false`, `nodir: true`),
//! `minimatch` 10 (segment syntax: `*`, `?`, classes, escapes, extglobs, `**`) and
//! `brace-expansion` 2 (`{a,b}` alternatives and `{1..3}` sequences).
//!
//! A pattern is relative to its root. Symbolic links and Windows junctions are never followed:
//! one on a pattern's literal prefix is reported and the pattern skipped, and one met by the walk
//! is reported and passed over. A file or folder whose name starts with a dot is matched only by a
//! pattern segment that starts with a literal dot. Ignore patterns match with dots allowed, as the
//! `glob` package's `Ignore` does.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::ScanError;

fn error(code: &str, message: &str) -> ScanError {
    ScanError { code: code.to_string(), message: message.to_string() }
}

// ---------------------------------------------------------------------------------------------
// validatePatterns

fn range_choices(body: &str) -> Option<f64> {
    // /^(-?\d+|[A-Za-z])\.\.(-?\d+|[A-Za-z])(?:\.\.(-?\d+))?$/u
    let parts: Vec<&str> = body.split("..").collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let number = |s: &str| {
        let digits = s.strip_prefix('-').unwrap_or(s);
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    };
    let letter = |s: &str| s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic();
    let end = |s: &str| number(s) || letter(s);
    if !end(parts[0]) || !end(parts[1]) || (parts.len() == 3 && !number(parts[2])) {
        return None;
    }
    let value = |s: &str| if number(s) { s.parse::<f64>().unwrap_or(f64::INFINITY) } else { f64::from(s.as_bytes()[0]) };
    let first = value(parts[0]);
    let last = value(parts[1]);
    let step = parts.get(2).map_or(1.0, |s| s.parse::<f64>().unwrap_or(f64::INFINITY)).abs();
    Some(((last - first).abs() / step).floor() + 1.0)
}

/// `validatePatterns`: counts, byte sizes, escapes from the root, and brace complexity.
pub(crate) fn validate_patterns(patterns: &[String]) -> Result<(), ScanError> {
    if patterns.len() > 8192 {
        return Err(error("SCAN_PATTERN_LIMIT", "Too many source glob patterns"));
    }
    let mut wildcard_count = 0usize;
    for pattern in patterns {
        if pattern.len() > 4096 {
            return Err(error("SCAN_PATTERN_LIMIT", "Source glob pattern exceeds its byte limit"));
        }
        let bytes = pattern.as_bytes();
        let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        if pattern.starts_with('/') || drive || pattern.split('/').any(|part| part == "..") || pattern.contains('\0') {
            return Err(error("SCAN_PATTERN_ESCAPE", "Source glob patterns must stay relative to the authorized root"));
        }
        let mut depth = 0usize;
        let mut groups: Vec<(usize, f64)> = Vec::new();
        let mut expansions = 1f64;
        let mut chars = pattern.char_indices();
        while let Some((index, character)) = chars.next() {
            match character {
                '\\' => {
                    chars.next();
                }
                '{' => {
                    depth += 1;
                    if depth > 8 {
                        return Err(error("SCAN_PATTERN_LIMIT", "Source glob brace nesting exceeds its limit"));
                    }
                    groups.push((index + 1, 1.0));
                }
                ',' => {
                    if let Some(last) = groups.last_mut() {
                        last.1 += 1.0;
                    }
                }
                '}' => {
                    depth = depth.saturating_sub(1);
                    let Some((start, mut choices)) = groups.pop() else { continue };
                    if let Some(range) = range_choices(&pattern[start..index]) {
                        choices = range;
                    }
                    expansions *= choices;
                    if !expansions.is_finite() || expansions > 128.0 || expansions.fract() != 0.0 {
                        return Err(error("SCAN_PATTERN_LIMIT", "Source glob expansion exceeds its limit"));
                    }
                }
                _ => {}
            }
        }
        if has_magic(pattern) {
            wildcard_count += 1;
            if wildcard_count > 512 {
                return Err(error("SCAN_PATTERN_LIMIT", "Too many wildcard source glob patterns"));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// brace-expansion

const ESC_SLASH: &str = "\u{0}SLASH\u{1}";
const ESC_OPEN: &str = "\u{0}OPEN\u{1}";
const ESC_CLOSE: &str = "\u{0}CLOSE\u{1}";
const ESC_COMMA: &str = "\u{0}COMMA\u{1}";
const ESC_PERIOD: &str = "\u{0}PERIOD\u{1}";

/// `balanced-match`: the first balanced `{ }` pair, as `(start, end)` byte offsets.
fn balanced(text: &str) -> Option<(usize, usize)> {
    let index_of = |c: char, from: isize| -> isize {
        let from = from.max(0) as usize;
        text.get(from..).and_then(|rest| rest.find(c)).map_or(-1, |i| (i + from) as isize)
    };
    let mut ai = index_of('{', 0);
    let mut bi = index_of('}', ai + 1);
    let mut i = ai;
    if ai < 0 || bi <= 0 {
        return None;
    }
    let mut begs: Vec<isize> = Vec::new();
    let mut left = text.len() as isize;
    let mut right = -1isize;
    let mut result: Option<(isize, isize)> = None;
    while i >= 0 && result.is_none() {
        if i == ai {
            begs.push(i);
            ai = index_of('{', i + 1);
        } else if begs.len() == 1 {
            result = begs.pop().map(|beg| (beg, bi));
        } else {
            if let Some(beg) = begs.pop() {
                if beg < left {
                    left = beg;
                    right = bi;
                }
            }
            bi = index_of('}', i + 1);
        }
        i = if ai < bi && ai >= 0 { ai } else { bi };
    }
    if !begs.is_empty() {
        result = Some((left, right));
    }
    result.and_then(|(start, end)| (start >= 0 && end >= 0).then_some((start as usize, end as usize)))
}

fn escape_braces(text: &str) -> String {
    text.replace("\\\\", ESC_SLASH).replace("\\{", ESC_OPEN).replace("\\}", ESC_CLOSE).replace("\\,", ESC_COMMA).replace("\\.", ESC_PERIOD)
}

fn unescape_braces(text: &str) -> String {
    text.replace(ESC_SLASH, "\\").replace(ESC_OPEN, "{").replace(ESC_CLOSE, "}").replace(ESC_COMMA, ",").replace(ESC_PERIOD, ".")
}

fn parse_comma_parts(text: &str) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let Some((start, end)) = balanced(text) else {
        return text.split(',').map(str::to_string).collect();
    };
    let (pre, body, post) = (&text[..start], &text[start + 1..end], &text[end + 1..]);
    let mut parts: Vec<String> = pre.split(',').map(str::to_string).collect();
    if let Some(last) = parts.last_mut() {
        last.push('{');
        last.push_str(body);
        last.push('}');
    }
    let mut post_parts = parse_comma_parts(post);
    if !post.is_empty() {
        if !post_parts.is_empty() {
            let first = post_parts.remove(0);
            if let Some(last) = parts.last_mut() {
                last.push_str(&first);
            }
        }
        parts.extend(post_parts);
    }
    parts
}

fn is_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn numeric(text: &str) -> i64 {
    // parseInt(str, 10) == str ? parseInt : charCodeAt(0)
    match text.parse::<i64>() {
        Ok(value) if value.to_string() == text || is_number(text) => value,
        _ => text.encode_utf16().next().map_or(0, i64::from),
    }
}

fn expand_inner(text: &str, is_top: bool) -> Vec<String> {
    let Some((start, end)) = balanced(text) else { return vec![text.to_string()] };
    let pre = &text[..start];
    let body = &text[start + 1..end];
    let post_text = &text[end + 1..];
    let post = if post_text.is_empty() { vec![String::new()] } else { expand_inner(post_text, false) };
    if pre.ends_with('$') {
        return post.iter().map(|p| format!("{pre}{{{body}}}{p}")).collect();
    }
    let parts: Vec<&str> = body.split("..").collect();
    let numeric_sequence = (parts.len() == 2 || parts.len() == 3) && parts.iter().all(|p| is_number(p));
    let letter = |s: &str| s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic();
    let alpha_sequence = (parts.len() == 2 || parts.len() == 3) && letter(parts[0]) && letter(parts[1]) && (parts.len() == 2 || is_number(parts[2]));
    let sequence = numeric_sequence || alpha_sequence;
    let options = body.contains(',');
    if !sequence && !options {
        // /,(?!,).*\}/ in the rest: this close brace is literal, and the search goes on.
        let literal_close = post_text.char_indices().any(|(i, c)| c == ',' && !post_text[i + 1..].starts_with(',') && post_text[i + 1..].contains('}'));
        if literal_close {
            return expand_inner(&format!("{pre}{{{body}{ESC_CLOSE}{post_text}"), is_top);
        }
        return vec![text.to_string()];
    }
    let mut n: Vec<String> = if sequence { parts.iter().map(|s| s.to_string()).collect() } else { parse_comma_parts(body) };
    if n.len() == 1 && !sequence {
        n = expand_inner(&n[0], false).into_iter().map(|s| format!("{{{s}}}")).collect();
        if n.len() == 1 {
            return post.iter().map(|p| format!("{pre}{}{p}", n[0])).collect();
        }
    }
    let values: Vec<String> = if sequence {
        let x = numeric(&n[0]);
        let y = numeric(&n[1]);
        let width = n[0].len().max(n[1].len());
        let mut increment = if n.len() == 3 { numeric(&n[2]).abs() } else { 1 };
        if increment == 0 {
            // Validation refuses a zero step before this is reached.
            return vec![text.to_string()];
        }
        let reverse = y < x;
        if reverse {
            increment = -increment;
        }
        let padded = n.iter().any(|s| {
            let s = s.strip_prefix('-').unwrap_or(s);
            s.len() > 1 && s.starts_with('0') && s.as_bytes()[1].is_ascii_digit()
        });
        let mut out = Vec::new();
        let mut i = x;
        while if reverse { i >= y } else { i <= y } {
            let value = if alpha_sequence {
                let c = char::from_u32(i as u32).map(String::from).unwrap_or_default();
                if c == "\\" { String::new() } else { c }
            } else {
                let mut c = i.to_string();
                if padded && width > c.len() {
                    let zeros = "0".repeat(width - c.len());
                    c = if i < 0 { format!("-{zeros}{}", &c[1..]) } else { format!("{zeros}{c}") };
                }
                c
            };
            out.push(value);
            if out.len() > 100_000 {
                break;
            }
            i += increment;
        }
        out
    } else {
        n.iter().flat_map(|el| expand_inner(el, false)).collect()
    };
    let mut expansions = Vec::new();
    for value in &values {
        for p in &post {
            let expansion = format!("{pre}{value}{p}");
            if !is_top || sequence || !expansion.is_empty() {
                expansions.push(expansion);
            }
        }
    }
    expansions
}

/// `minimatch.braceExpand`: brace-expansion runs only when the pattern holds a `{...}` pair.
pub(crate) fn brace_expand(pattern: &str) -> Vec<String> {
    // /\{(?:(?!\{).)*\}/
    let has_pair = pattern.char_indices().any(|(i, c)| c == '{' && pattern[i + 1..].split('{').next().is_some_and(|run| run.contains('}')));
    if !has_pair {
        return vec![pattern.to_string()];
    }
    let mut text = pattern.to_string();
    if text.starts_with("{}") {
        text = format!("\\{{\\}}{}", &text[2..]);
    }
    expand_inner(&escape_braces(&text), true).iter().map(|s| unescape_braces(s)).collect()
}

// ---------------------------------------------------------------------------------------------
// Segment syntax (minimatch)

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Posix(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtKind {
    One,      // @( )
    Optional, // ?( )
    Any,      // *( )
    Some,     // +( )
    Not,      // !( )
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Lit(char),
    Question,
    Star,
    Class { negated: bool, items: Vec<ClassItem> },
    Ext(ExtKind, Vec<Vec<Token>>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Segment {
    Literal(String),
    Magic(Vec<Token>),
    Globstar,
}

const POSIX_CLASSES: [&str; 12] = ["alnum", "alpha", "ascii", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space", "upper"];

fn posix_matches(class: &str, c: char) -> bool {
    match class {
        "alnum" => c.is_alphanumeric(),
        "alpha" => c.is_alphabetic(),
        "ascii" => c.is_ascii(),
        "blank" => c == ' ' || c == '\t',
        "cntrl" => c.is_control(),
        "digit" => c.is_numeric(),
        "graph" => !c.is_whitespace() && !c.is_control(),
        "lower" => c.is_lowercase(),
        "print" => !c.is_control(),
        "punct" => c.is_ascii_punctuation(),
        "space" => c.is_whitespace(),
        "upper" => c.is_uppercase(),
        _ => false,
    }
}

/// `parseClass`: the class starting at `chars[start] == '['`, or None when it does not close.
fn parse_class(chars: &[char], start: usize) -> Option<(Token, usize)> {
    let mut i = start + 1;
    let mut negated = false;
    if matches!(chars.get(i), Some('!') | Some('^')) {
        negated = true;
        i += 1;
    }
    let mut items = Vec::new();
    let first = i;
    while i < chars.len() {
        let c = chars[i];
        if c == ']' && i > first {
            return Some((Token::Class { negated, items }, i + 1));
        }
        if c == '[' && chars.get(i + 1) == Some(&':') {
            let rest: String = chars[i + 2..].iter().collect();
            if let Some(name) = POSIX_CLASSES.iter().find(|name| rest.starts_with(&format!("{name}:]"))) {
                items.push(ClassItem::Posix(name));
                i += 2 + name.len() + 2;
                continue;
            }
        }
        let (value, next) = if c == '\\' && i + 1 < chars.len() { (chars[i + 1], i + 2) } else { (c, i + 1) };
        if chars.get(next) == Some(&'-') && chars.get(next + 1).is_some_and(|&end| end != ']') {
            let (end, after) = if chars[next + 1] == '\\' && next + 2 < chars.len() { (chars[next + 2], next + 3) } else { (chars[next + 1], next + 2) };
            if end >= value {
                items.push(ClassItem::Range(value, end));
            }
            i = after;
            continue;
        }
        items.push(ClassItem::Char(value));
        i = next;
    }
    None
}

/// Tokens of `chars[*pos..]` up to `stop` (`)` or `|` inside an extglob), or the end.
fn parse_tokens(chars: &[char], pos: &mut usize, nested: bool) -> Vec<Token> {
    let mut tokens = Vec::new();
    while *pos < chars.len() {
        let c = chars[*pos];
        if nested && (c == ')' || c == '|') {
            return tokens;
        }
        if matches!(c, '?' | '*' | '+' | '@' | '!') && chars.get(*pos + 1) == Some(&'(') {
            if let Some((token, next)) = parse_ext(chars, *pos) {
                tokens.push(token);
                *pos = next;
                continue;
            }
        }
        match c {
            '\\' => {
                *pos += 1;
                // A trailing backslash is a literal backslash.
                tokens.push(Token::Lit(chars.get(*pos).copied().unwrap_or('\\')));
                *pos += 1;
            }
            '*' => {
                if tokens.last() != Some(&Token::Star) {
                    tokens.push(Token::Star);
                }
                *pos += 1;
            }
            '?' => {
                tokens.push(Token::Question);
                *pos += 1;
            }
            '[' => match parse_class(chars, *pos) {
                Some((token, next)) => {
                    tokens.push(token);
                    *pos = next;
                }
                None => {
                    tokens.push(Token::Lit('['));
                    *pos += 1;
                }
            },
            _ => {
                tokens.push(Token::Lit(c));
                *pos += 1;
            }
        }
    }
    tokens
}

fn parse_ext(chars: &[char], start: usize) -> Option<(Token, usize)> {
    let kind = match chars[start] {
        '@' => ExtKind::One,
        '?' => ExtKind::Optional,
        '*' => ExtKind::Any,
        '+' => ExtKind::Some,
        _ => ExtKind::Not,
    };
    let mut pos = start + 2;
    let mut alternatives = Vec::new();
    loop {
        let alternative = parse_tokens(chars, &mut pos, true);
        alternatives.push(alternative);
        match chars.get(pos) {
            Some('|') => pos += 1,
            Some(')') => return Some((Token::Ext(kind, alternatives), pos + 1)),
            _ => return None,
        }
    }
}

fn magic(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| !matches!(t, Token::Lit(_)))
}

pub(crate) fn compile_segment(text: &str) -> Segment {
    if text == "**" {
        return Segment::Globstar;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut pos = 0;
    let tokens = parse_tokens(&chars, &mut pos, false);
    if magic(&tokens) { Segment::Magic(tokens) } else { Segment::Literal(tokens.iter().map(|t| if let Token::Lit(c) = t { *c } else { ' ' }).collect()) }
}

fn class_matches(negated: bool, items: &[ClassItem], c: char) -> bool {
    let found = items.iter().any(|item| match item {
        ClassItem::Char(x) => *x == c,
        ClassItem::Range(a, b) => *a <= c && c <= *b,
        ClassItem::Posix(name) => posix_matches(name, c),
    });
    found != negated
}

/// Matches `tokens` against `name[pos..]`, then calls `rest` with the position reached.
fn match_tokens(tokens: &[Token], name: &[char], pos: usize, rest: &dyn Fn(usize) -> bool) -> bool {
    let Some((first, others)) = tokens.split_first() else { return rest(pos) };
    let next = |p: usize| match_tokens(others, name, p, rest);
    match first {
        Token::Lit(c) => name.get(pos) == Some(c) && next(pos + 1),
        Token::Question => pos < name.len() && next(pos + 1),
        Token::Class { negated, items } => name.get(pos).is_some_and(|&c| class_matches(*negated, items, c)) && next(pos + 1),
        Token::Star => (pos..=name.len()).any(next),
        Token::Ext(kind, alternatives) => {
            let one = |p: usize, then: &dyn Fn(usize) -> bool| alternatives.iter().any(|alt| match_tokens(alt, name, p, then));
            match kind {
                ExtKind::One => one(pos, &next),
                ExtKind::Optional => next(pos) || one(pos, &next),
                ExtKind::Any | ExtKind::Some => {
                    fn repeat(p: usize, at_least_one: bool, alternatives: &[Vec<Token>], name: &[char], next: &dyn Fn(usize) -> bool) -> bool {
                        if !at_least_one && next(p) {
                            return true;
                        }
                        alternatives.iter().any(|alt| match_tokens(alt, name, p, &|q| q > p && repeat(q, false, alternatives, name, next)))
                    }
                    repeat(pos, *kind == ExtKind::Some, alternatives, name, &next)
                }
                ExtKind::Not => {
                    // (?:(?!(?:alternatives)rest$)[^/]*?)
                    if one(pos, &next) {
                        return false;
                    }
                    (pos..=name.len()).any(next)
                }
            }
        }
    }
}

impl Segment {
    /// Whether one path segment `name` matches; `dot` lets wildcards match a leading dot.
    pub(crate) fn matches(&self, name: &str, dot: bool) -> bool {
        match self {
            Segment::Literal(text) => text == name,
            Segment::Globstar => name != "." && name != ".." && (dot || !name.starts_with('.')),
            Segment::Magic(tokens) => {
                let explicit_dot = tokens.first() == Some(&Token::Lit('.'));
                if !explicit_dot && (name == "." || name == "..") {
                    return false;
                }
                if name.starts_with('.') && !dot && !explicit_dot {
                    return false;
                }
                let chars: Vec<char> = name.chars().collect();
                match_tokens(tokens, &chars, 0, &|p| p == chars.len())
            }
        }
    }
}

/// One expanded pattern: its segments, and whether a trailing slash made it name folders only.
#[derive(Clone, Debug)]
pub(crate) struct Compiled {
    pub(crate) segments: Vec<Segment>,
    pub(crate) directories_only: bool,
}

/// `new Minimatch(pattern).set`: brace expansion, slash split and the level-two optimizations
/// (`.` parts dropped, `**/**` collapsed).
pub(crate) fn compile(pattern: &str) -> Vec<Compiled> {
    let mut out = Vec::new();
    for expanded in brace_expand(pattern) {
        let raw: Vec<&str> = expanded.split('/').collect();
        let directories_only = raw.len() > 1 && raw.last() == Some(&"");
        let mut segments: Vec<Segment> = Vec::new();
        for part in raw.iter().filter(|p| !p.is_empty() && **p != ".") {
            let segment = compile_segment(part);
            if segment == Segment::Globstar && segments.last() == Some(&Segment::Globstar) {
                continue;
            }
            segments.push(segment);
        }
        out.push(Compiled { segments, directories_only });
    }
    out
}

/// `hasMagic(pattern, { magicalBraces: true })`.
pub(crate) fn has_magic(pattern: &str) -> bool {
    // `hasMagic` builds a Minimatch with comments and negation on.
    if pattern.starts_with('#') {
        return false;
    }
    let pattern = pattern.trim_start_matches('!');
    let set = compile(pattern);
    set.len() > 1 || set.iter().any(|c| c.segments.iter().any(|s| !matches!(s, Segment::Literal(_))))
}

/// Matches whole relative paths (`/`-separated) against a compiled pattern.
fn match_path(segments: &[Segment], names: &[&str], dot: bool) -> bool {
    match segments.split_first() {
        None => names.is_empty(),
        Some((Segment::Globstar, rest)) => {
            if rest.is_empty() {
                // A trailing `**` takes every remaining part, a trailing empty one included.
                return names.iter().enumerate().all(|(i, n)| (n.is_empty() && i + 1 == names.len()) || Segment::Globstar.matches(n, dot));
            }
            for skip in 0..=names.len() {
                if match_path(rest, &names[skip..], dot) {
                    return true;
                }
                if skip < names.len() && !Segment::Globstar.matches(names[skip], dot) {
                    return false;
                }
            }
            false
        }
        Some((segment, rest)) => names.first().is_some_and(|name| segment.matches(name, dot)) && match_path(rest, &names[1..], dot),
    }
}

/// `glob`'s `Ignore`: patterns that drop a path, and those that also drop a folder's children.
pub(crate) struct Ignore {
    patterns: Vec<Compiled>,
}

impl Ignore {
    pub(crate) fn new(raw: &[String]) -> Ignore {
        Ignore { patterns: raw.iter().flat_map(|p| compile(p)).collect() }
    }

    fn matches(&self, compiled: &Compiled, path: &str) -> bool {
        let names: Vec<&str> = path.split('/').collect();
        match_path(&compiled.segments, &names, true)
    }

    /// `rule.match(relative)` for a literal pattern's file.
    pub(crate) fn matches_relative(&self, relative: &str) -> bool {
        self.patterns.iter().any(|p| self.matches(p, relative))
    }

    /// `ignored`: the path or the path with a trailing slash matches.
    pub(crate) fn ignored(&self, relative: &str) -> bool {
        let relative = if relative.is_empty() { "." } else { relative };
        let with_slash = format!("{relative}/");
        self.patterns.iter().any(|p| self.matches(p, relative) || self.matches(p, &with_slash))
    }

    /// `childrenIgnored`: a pattern ending in `**` matches the folder with a trailing slash.
    pub(crate) fn children_ignored(&self, relative: &str) -> bool {
        let relative = if relative.is_empty() { "." } else { relative };
        let with_slash = format!("{relative}/");
        self.patterns.iter().filter(|p| p.segments.last() == Some(&Segment::Globstar)).any(|p| self.matches(p, &with_slash))
    }
}

// ---------------------------------------------------------------------------------------------
// iterateFiles

/// Undo `\` escapes, as `unescape` from `glob` does.
fn unescape(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    let mut chars = part.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// `path.resolve(current, name)` kept relative to the walk's root: returns the relative parts.
fn resolve_relative(current: &[String], name: &str) -> Option<Vec<String>> {
    let mut parts = current.to_vec();
    for piece in name.split(['/', '\\']) {
        match piece {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other.to_string()),
        }
    }
    Some(parts)
}

/// What a walk of one root found.
#[derive(Default)]
pub(crate) struct Walk {
    /// Root-relative paths with forward slashes, in the order found.
    pub(crate) files: Vec<String>,
    /// Root-relative paths of symbolic links and junctions the walk did not follow.
    pub(crate) skipped_links: Vec<String>,
}

fn join(root: &Path, relative: &[String]) -> PathBuf {
    let mut path = root.to_path_buf();
    for part in relative {
        path.push(part);
    }
    path
}

/// `iterateFiles`: the regular files under `cwd` that a pattern matches, without following links.
pub(crate) fn iterate_files(patterns: &[String], ignore: &[String], cwd: &Path) -> Result<Walk, ScanError> {
    validate_patterns(patterns)?;
    validate_patterns(ignore)?;
    let excluded = Ignore::new(ignore);
    let mut walk = Walk::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut allowed: Vec<&String> = Vec::new();
    let mut unique: HashSet<&String> = HashSet::new();
    for pattern in patterns {
        if !unique.insert(pattern) {
            continue;
        }
        let mut current: Vec<String> = Vec::new();
        let mut ok = true;
        let mut literal = true;
        let mut final_is_file = false;
        for part in pattern.split('/') {
            if has_magic(part) {
                literal = false;
                break;
            }
            let name = unescape(part);
            let Some(candidate) = resolve_relative(&current, &name) else {
                return Err(error("SCAN_PATTERN_ESCAPE", "Literal glob prefix escaped its authorized root"));
            };
            let metadata = match fs::symlink_metadata(join(cwd, &candidate)) {
                Ok(metadata) => metadata,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                    ok = false;
                    break;
                }
                // ENOTDIR on Windows comes back as a generic error for a file used as a folder.
                Err(e) if e.raw_os_error() == Some(267) || e.raw_os_error() == Some(3) => {
                    ok = false;
                    break;
                }
                Err(e) => return Err(error("SCAN_IO_FAILED", &format!("cannot inspect a source path: {e}"))),
            };
            if metadata.file_type().is_symlink() {
                walk.skipped_links.push(candidate.join("/"));
                ok = false;
                break;
            }
            final_is_file = metadata.is_file();
            current = candidate;
        }
        if !ok {
            continue;
        }
        if literal {
            if !final_is_file {
                continue;
            }
            let relative = current.join("/");
            if excluded.matches_relative(&relative) {
                continue;
            }
            if seen.insert(relative.clone()) {
                walk.files.push(relative);
            }
        } else {
            allowed.push(pattern);
        }
    }
    if allowed.is_empty() {
        return Ok(walk);
    }
    // Group the expanded patterns by their literal prefix and walk each prefix once.
    let mut starts: Vec<(Vec<String>, Vec<Vec<Segment>>)> = Vec::new();
    for pattern in allowed {
        for compiled in compile(pattern) {
            if compiled.directories_only || compiled.segments.is_empty() {
                continue;
            }
            let split = compiled.segments.iter().position(|s| !matches!(s, Segment::Literal(_))).unwrap_or(compiled.segments.len() - 1);
            let prefix: Vec<String> = compiled.segments[..split].iter().map(|s| if let Segment::Literal(t) = s { t.clone() } else { String::new() }).collect();
            let rest = compiled.segments[split..].to_vec();
            match starts.iter_mut().find(|(p, _)| *p == prefix) {
                Some((_, list)) => list.push(rest),
                None => starts.push((prefix, vec![rest])),
            }
        }
    }
    for (prefix, rests) in starts {
        let Some(prefix) = resolve_relative(&[], &prefix.join("/")) else {
            return Err(error("SCAN_PATTERN_ESCAPE", "Glob result escaped its authorized root"));
        };
        // A link on the literal prefix is never followed.
        let mut through_link = false;
        for depth in 1..=prefix.len() {
            match fs::symlink_metadata(join(cwd, &prefix[..depth])) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    walk.skipped_links.push(prefix[..depth].join("/"));
                    through_link = true;
                    break;
                }
                Ok(metadata) if metadata.is_dir() => {}
                _ => {
                    through_link = true;
                    break;
                }
            }
        }
        if through_link {
            continue;
        }
        let relative = prefix.join("/");
        if !relative.is_empty() && excluded.children_ignored(&relative) {
            continue;
        }
        let mut states: Vec<(usize, usize)> = (0..rests.len()).map(|p| (p, 0)).collect();
        closure(&rests, &mut states);
        walk_directory(&rests, &excluded, &join(cwd, &prefix), &relative, &states, &mut seen, &mut walk);
    }
    Ok(walk)
}

/// States `(pattern, segment)` with every `**` that can match nothing skipped.
fn closure(patterns: &[Vec<Segment>], states: &mut Vec<(usize, usize)>) {
    let mut i = 0;
    while i < states.len() {
        let (p, s) = states[i];
        if patterns[p].get(s) == Some(&Segment::Globstar) && !states.contains(&(p, s + 1)) {
            states.push((p, s + 1));
        }
        i += 1;
    }
}

fn walk_directory(
    patterns: &[Vec<Segment>],
    excluded: &Ignore,
    directory: &Path,
    prefix: &str,
    states: &[(usize, usize)],
    seen: &mut HashSet<String>,
    walk: &mut Walk,
) {
    let Ok(entries) = fs::read_dir(directory) else { return };
    let mut entries: Vec<fs::DirEntry> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let Ok(file_type) = entry.file_type() else { continue };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
        let mut next: Vec<(usize, usize)> = Vec::new();
        for &(p, s) in states {
            let Some(segment) = patterns[p].get(s) else { continue };
            let target = if *segment == Segment::Globstar { (p, s) } else { (p, s + 1) };
            if segment.matches(&name, false) && !next.contains(&target) {
                next.push(target);
            }
        }
        closure(patterns, &mut next);
        if next.is_empty() {
            continue;
        }
        let relative = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        if file_type.is_symlink() {
            walk.skipped_links.push(relative);
            continue;
        }
        if file_type.is_dir() {
            if !excluded.children_ignored(&relative) {
                walk_directory(patterns, excluded, &entry.path(), &relative, &next, seen, walk);
            }
        } else if file_type.is_file() && next.iter().any(|&(p, s)| s == patterns[p].len()) && !excluded.ignored(&relative) && seen.insert(relative.clone()) {
            walk.files.push(relative);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, path: &str) -> bool {
        let names: Vec<&str> = path.split('/').collect();
        compile(pattern).iter().any(|c| !c.directories_only && match_path(&c.segments, &names, false))
    }

    #[test]
    fn globstar_braces_dots_and_escapes() {
        assert!(matches("common/ideas/**/*.txt", "common/ideas/a.txt"));
        assert!(matches("common/ideas/**/*.txt", "common/ideas/x/y/a.txt"));
        assert!(!matches("common/ideas/**/*.txt", "common/ideas/a.TXT"));
        assert!(!matches("common/ideas/**/*.txt", "common/ideas/.hidden.txt"));
        assert!(!matches("common/ideas/**/*.txt", "common/ideas/.git/a.txt"));
        assert!(matches("localisation/english/**/*.{yml,yaml}", "localisation/english/sub/a.yaml"));
        assert!(matches("a/\\(1\\).txt", "a/(1).txt"));
        assert!(matches("a/[ab].txt", "a/b.txt"));
        assert!(!matches("a/[!ab].txt", "a/b.txt"));
        assert!(matches("a/{1..3}.txt", "a/2.txt"));
        assert!(!matches("a/{1..3}.txt", "a/4.txt"));
        assert!(matches("a/{01..10}.txt", "a/07.txt"));
        assert!(matches("a/@(x|y).txt", "a/y.txt"));
        assert!(matches("a/+(x|y).txt", "a/xyx.txt"));
        assert!(!matches("a/!(x).txt", "a/x.txt"));
        assert!(matches("a/!(x).txt", "a/z.txt"));
        assert!(matches("a/.b/*.txt", "a/.b/c.txt"));
        assert!(matches("a/x{y}.txt", "a/x{y}.txt"));
        assert!(matches("a/x\\{y\\}.txt", "a/x{y}.txt"));
    }

    #[test]
    fn brace_expansion_follows_the_npm_package() {
        assert_eq!(brace_expand("a{b,c}d"), ["abd", "acd"]);
        assert_eq!(brace_expand("a{b,{c,d}}e"), ["abe", "ace", "ade"]);
        assert_eq!(brace_expand("{a..c}"), ["a", "b", "c"]);
        assert_eq!(brace_expand("{3..1}"), ["3", "2", "1"]);
        assert_eq!(brace_expand("{1..7..3}"), ["1", "4", "7"]);
        assert_eq!(brace_expand("x{a}y"), ["x{a}y"]);
        assert_eq!(brace_expand("x{}y"), ["x{}y"]);
    }

    #[test]
    fn validation_refuses_escapes_and_oversized_expansions() {
        let refuse = |p: &str| validate_patterns(&[p.to_string()]).err().map(|e| e.code);
        assert_eq!(refuse("../x/*.txt").as_deref(), Some("SCAN_PATTERN_ESCAPE"));
        assert_eq!(refuse("/abs/*.txt").as_deref(), Some("SCAN_PATTERN_ESCAPE"));
        assert_eq!(refuse("C:/x").as_deref(), Some("SCAN_PATTERN_ESCAPE"));
        assert_eq!(refuse("a\0b").as_deref(), Some("SCAN_PATTERN_ESCAPE"));
        assert_eq!(refuse("{1..200}").as_deref(), Some("SCAN_PATTERN_LIMIT"));
        assert_eq!(refuse("{1..2..0}").as_deref(), Some("SCAN_PATTERN_LIMIT"));
        assert_eq!(refuse("{a,b}{c,d}{e,f}{g,h}{i,j}{k,l}{m,n}{o,p}").as_deref(), Some("SCAN_PATTERN_LIMIT"));
        assert_eq!(refuse("{{{{{{{{{a}}}}}}}}}").as_deref(), Some("SCAN_PATTERN_LIMIT"));
        assert_eq!(refuse(&"a".repeat(4097)).as_deref(), Some("SCAN_PATTERN_LIMIT"));
        assert!(validate_patterns(&vec!["*.txt".to_string(); 513]).is_err());
        let many: Vec<String> = (0..513).map(|i| format!("{i}/*.txt")).collect();
        assert_eq!(validate_patterns(&many).err().map(|e| e.code).as_deref(), Some("SCAN_PATTERN_LIMIT"));
        assert!(validate_patterns(&["a/{1..3}.txt".into()]).is_ok());
    }

    #[test]
    fn ignore_drops_generated_folders_with_dots() {
        let ignore = Ignore::new(&["**/.hoi4-agent/**".to_string()]);
        assert!(ignore.ignored("x/.hoi4-agent/a.txt"));
        assert!(ignore.ignored(".hoi4-agent"));
        assert!(ignore.children_ignored(".hoi4-agent"));
        assert!(!ignore.ignored("x/a.txt"));
    }
}
