//! A Clausewitz reader with the node model of the TypeScript core: entries are scalars,
//! assignments or blocks, offsets count UTF-16 code units of the decoded text, and positions
//! follow `positionAt`. `source_lookup` navigates and locates with it, so a nested key path or an
//! entry index means the same thing as in the TypeScript reply.
//!
//! Adapted from `src/hoi4_agent_tools/core/source/lexer.ts` (`lexClausewitz`,
//! `createSourceLineIndex`, `positionAt`) and `core/source/parser.ts` (`Parser`). Only whether a
//! document holds an error or blocker diagnostic is kept, because that is all the tools read.

use crate::util::is_js_space;

const MAX_NESTING: usize = 256;
const MAX_BYTES: usize = 33_554_432;
const TOKEN_LIMIT: usize = 4_000_000;
const LINE_LIMIT: usize = 2_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Scalar {
    pub start: usize,
    pub end: usize,
    pub value: String,
    pub quoted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    pub start: usize,
    pub end: usize,
    pub key: Scalar,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub start: usize,
    pub end: usize,
    pub entries: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Scalar(Scalar),
    Block(Block),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Scalar(Scalar),
    Assignment(Assignment),
    Block(Block),
}

impl Node {
    pub fn start(&self) -> usize {
        match self {
            Node::Scalar(scalar) => scalar.start,
            Node::Assignment(assignment) => assignment.start,
            Node::Block(block) => block.start,
        }
    }

    pub fn end(&self) -> usize {
        match self {
            Node::Scalar(scalar) => scalar.end,
            Node::Assignment(assignment) => assignment.end,
            Node::Block(block) => block.end,
        }
    }

    /// The value of an assignment, or the node itself.
    pub fn value(&self) -> ValueRef<'_> {
        match self {
            Node::Scalar(scalar) => ValueRef::Scalar(scalar),
            Node::Block(block) => ValueRef::Block(block),
            Node::Assignment(assignment) => match &assignment.value {
                Value::Scalar(scalar) => ValueRef::Scalar(scalar),
                Value::Block(block) => ValueRef::Block(block),
            },
        }
    }

    /// The key of an assignment.
    pub fn key(&self) -> Option<&str> {
        match self {
            Node::Assignment(assignment) => Some(&assignment.key.value),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ValueRef<'a> {
    Scalar(&'a Scalar),
    Block(&'a Block),
}

impl ValueRef<'_> {
    pub fn kind(&self) -> &'static str {
        match self {
            ValueRef::Scalar(_) => "scalar",
            ValueRef::Block(_) => "block",
        }
    }
}

/// A position of the decoded text: 1-based line and column, and the offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub column: usize,
    pub offset: usize,
}

pub struct Document {
    /// The decoded text without a byte order mark.
    pub text: String,
    pub units: Vec<u16>,
    pub line_starts: Vec<usize>,
    pub root: Block,
    /// An error or blocker diagnostic: the document cannot be navigated.
    pub has_errors: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Whitespace,
    Comment,
    String,
    Atom,
    Operator,
    LeftBrace,
    RightBrace,
    Invalid,
}

#[derive(Clone, Copy)]
struct Token {
    kind: Kind,
    start: usize,
    end: usize,
}

fn is_space(unit: u16) -> bool {
    if unit < 128 {
        return unit == 32 || (9..=13).contains(&unit);
    }
    unit > 159 && char::from_u32(u32::from(unit)).is_some_and(is_js_space)
}

fn starts_operator(units: &[u16], index: usize) -> bool {
    match units.get(index).copied() {
        Some(unit) if [b'=', b'<', b'>', b'!'].contains(&(unit as u8)) && unit < 128 => true,
        Some(unit) if unit == u16::from(b'?') => units.get(index + 1).copied() == Some(u16::from(b'=')),
        _ => false,
    }
}

/// `createSourceLineIndex`: the line starts, and whether the line limit was reached.
fn line_index(units: &[u16]) -> (Vec<usize>, bool) {
    let mut starts = vec![0usize];
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if unit == 13 || unit == 10 {
            if unit == 13 && units.get(index + 1).copied() == Some(10) {
                index += 1;
            }
            if starts.len() >= LINE_LIMIT {
                return (starts, true);
            }
            starts.push(index + 1);
        }
        index += 1;
    }
    (starts, false)
}

/// `lexClausewitz`; the second value says whether it found an error or blocker.
fn lex(units: &[u16]) -> (Vec<Token>, bool) {
    let mut tokens: Vec<Token> = Vec::new();
    let mut errors = false;
    let mut index = 0;
    let length = units.len();
    while index < length {
        if tokens.len() >= TOKEN_LIMIT {
            errors = true;
            break;
        }
        let start = index;
        let current = units[index];
        if is_space(current) {
            while index < length && is_space(units[index]) {
                index += if units[index] == 13 && units.get(index + 1).copied() == Some(10) { 2 } else { 1 };
            }
            tokens.push(Token { kind: Kind::Whitespace, start, end: index });
            continue;
        }
        if current == u16::from(b'#') {
            while index < length && units[index] != 10 && units[index] != 13 {
                index += 1;
            }
            tokens.push(Token { kind: Kind::Comment, start, end: index });
            continue;
        }
        if current == u16::from(b'{') || current == u16::from(b'}') {
            index += 1;
            tokens.push(Token { kind: if current == u16::from(b'{') { Kind::LeftBrace } else { Kind::RightBrace }, start, end: index });
            continue;
        }
        if current == u16::from(b'"') {
            index += 1;
            let mut terminated = false;
            while index < length {
                if units[index] == u16::from(b'\\') {
                    index += 1;
                    if index < length {
                        let escaped = units[index];
                        index += if escaped == 13 && units.get(index + 1).copied() == Some(10) { 2 } else { 1 };
                        if escaped != u16::from(b'\\') && escaped != u16::from(b'"') {
                            errors = true;
                        }
                    }
                    continue;
                }
                if units[index] == u16::from(b'"') {
                    index += 1;
                    terminated = true;
                    break;
                }
                index += if units[index] == 13 && units.get(index + 1).copied() == Some(10) { 2 } else { 1 };
            }
            tokens.push(Token { kind: if terminated { Kind::String } else { Kind::Invalid }, start, end: index });
            if !terminated {
                errors = true;
            }
            if terminated && units[start..index].iter().any(|&unit| unit == 13 || unit == 10) {
                errors = true;
            }
            continue;
        }
        if starts_operator(units, index) {
            index += 1;
            if units.get(index).copied() == Some(u16::from(b'=')) {
                index += 1;
            }
            tokens.push(Token { kind: Kind::Operator, start, end: index });
            let operator: Vec<u16> = units[start..index].to_vec();
            let known: [&[u8]; 4] = [b"=", b"<", b">", b"?="];
            let text: Vec<u8> = operator.iter().map(|&unit| unit as u8).collect();
            if !known.contains(&text.as_slice()) {
                errors = true;
            }
            continue;
        }
        while index < length {
            let character = units[index];
            if is_space(character)
                || character == u16::from(b'#')
                || character == u16::from(b'{')
                || character == u16::from(b'}')
                || character == u16::from(b'"')
                || starts_operator(units, index)
            {
                break;
            }
            index += 1;
        }
        if index == start {
            index += 1;
            tokens.push(Token { kind: Kind::Invalid, start, end: index });
            errors = true;
        } else {
            tokens.push(Token { kind: Kind::Atom, start, end: index });
        }
    }
    (tokens, errors)
}

struct Parser<'a> {
    tokens: &'a [Token],
    units: &'a [u16],
    index: usize,
    errors: bool,
}

fn is_trivia(token: &Token) -> bool {
    matches!(token.kind, Kind::Whitespace | Kind::Comment)
}

impl Parser<'_> {
    fn text(&self, token: Token) -> String {
        String::from_utf16_lossy(&self.units[token.start..token.end])
    }

    fn scalar_value(&self, token: Token) -> String {
        if token.kind != Kind::String {
            return self.text(token);
        }
        // `token.text.slice(1, -1).replace(/\\(["\\])/gu, '$1')`
        let inner = &self.units[token.start + 1..token.end - 1];
        let mut out: Vec<u16> = Vec::with_capacity(inner.len());
        let mut index = 0;
        while index < inner.len() {
            if inner[index] == u16::from(b'\\') && index + 1 < inner.len() && (inner[index + 1] == u16::from(b'"') || inner[index + 1] == u16::from(b'\\')) {
                out.push(inner[index + 1]);
                index += 2;
            } else {
                out.push(inner[index]);
                index += 1;
            }
        }
        String::from_utf16_lossy(&out)
    }

    fn next_significant(&mut self) -> Option<Token> {
        while self.index < self.tokens.len() && is_trivia(&self.tokens[self.index]) {
            self.index += 1;
        }
        self.tokens.get(self.index).copied()
    }

    fn peek_significant(&self) -> Option<Token> {
        self.tokens[self.index..].iter().find(|token| !is_trivia(token)).copied()
    }

    fn consume_significant(&mut self) -> Option<Token> {
        let token = self.next_significant();
        if token.is_some() {
            self.index += 1;
        }
        token
    }

    fn parse_root(&mut self, length: usize) -> Block {
        let mut root = self.parse_block(None, 0);
        root.start = 0;
        root.end = length;
        root
    }

    fn parse_block(&mut self, open: Option<Token>, depth: usize) -> Block {
        if let Some(open) = open
            && depth > MAX_NESTING
        {
            return self.parse_over_limit(open);
        }
        let mut entries = Vec::new();
        let mut close: Option<Token> = None;
        while self.next_significant().is_some() {
            let token = self.peek_significant();
            if token.is_some_and(|token| token.kind == Kind::RightBrace) {
                close = self.consume_significant();
                if open.is_none() {
                    self.errors = true;
                    continue;
                }
                break;
            }
            if let Some(entry) = self.parse_entry(depth) {
                entries.push(entry);
            }
        }
        if open.is_some() && close.is_none() {
            self.errors = true;
        }
        Block { start: open.map_or(0, |token| token.start), end: close.map_or(self.units.len(), |token| token.end), entries }
    }

    fn parse_over_limit(&mut self, open: Token) -> Block {
        self.errors = true;
        let mut nesting = 1;
        let mut close: Option<Token> = None;
        while self.next_significant().is_some() {
            let token = self.consume_significant().expect("a significant token");
            if token.kind == Kind::LeftBrace {
                nesting += 1;
            } else if token.kind == Kind::RightBrace {
                nesting -= 1;
                if nesting == 0 {
                    close = Some(token);
                    break;
                }
            }
        }
        Block { start: open.start, end: close.map_or(self.units.len(), |token| token.end), entries: Vec::new() }
    }

    fn parse_entry(&mut self, depth: usize) -> Option<Node> {
        let token = self.consume_significant()?;
        if token.kind == Kind::LeftBrace {
            return Some(Node::Block(self.parse_block(Some(token), depth + 1)));
        }
        if !matches!(token.kind, Kind::Atom | Kind::String | Kind::Invalid) {
            self.errors = true;
            return None;
        }
        let scalar = Scalar { start: token.start, end: token.end, value: self.scalar_value(token), quoted: token.kind == Kind::String };
        let operator = self.peek_significant();
        if operator.is_none_or(|operator| operator.kind != Kind::Operator) {
            return Some(Node::Scalar(scalar));
        }
        self.consume_significant();
        let Some(value_token) = self.consume_significant() else {
            self.errors = true;
            return Some(Node::Scalar(scalar));
        };
        let value = match value_token.kind {
            Kind::LeftBrace => Value::Block(self.parse_block(Some(value_token), depth + 1)),
            Kind::Atom | Kind::String | Kind::Invalid => Value::Scalar(Scalar {
                start: value_token.start,
                end: value_token.end,
                value: self.scalar_value(value_token),
                quoted: value_token.kind == Kind::String,
            }),
            _ => {
                self.errors = true;
                Value::Scalar(Scalar { start: value_token.start, end: value_token.end, value: self.text(value_token), quoted: false })
            }
        };
        let end = match &value {
            Value::Scalar(scalar) => scalar.end,
            Value::Block(block) => block.end,
        };
        Some(Node::Assignment(Assignment { start: scalar.start, end, key: scalar.clone(), value }))
    }
}

impl Document {
    /// `parseClausewitz` over the file's bytes.
    pub fn parse(bytes: &[u8]) -> Document {
        let (decoded, _) = hoi4_engine::symbol_index::reader::decode(bytes);
        let text = decoded.into_owned();
        let units: Vec<u16> = text.encode_utf16().collect();
        let (line_starts, line_limit) = line_index(&units);
        if bytes.len() > MAX_BYTES || line_limit {
            let length = units.len();
            return Document {
                text,
                units,
                line_starts: if bytes.len() > MAX_BYTES { vec![0] } else { line_starts },
                root: Block { start: 0, end: length, entries: Vec::new() },
                has_errors: true,
            };
        }
        let (tokens, lex_errors) = lex(&units);
        let mut parser = Parser { tokens: &tokens, units: &units, index: 0, errors: false };
        let root = parser.parse_root(units.len());
        let has_errors = lex_errors || parser.errors;
        Document { text, units, line_starts, root, has_errors }
    }

    /// `positionAt(lineIndex, offset)`.
    pub fn position(&self, offset: usize) -> Position {
        let length = self.units.len();
        let bounded = offset.min(length);
        let (mut low, mut high) = (0usize, self.line_starts.len());
        while low < high {
            let middle = low + (high - low) / 2;
            if self.line_starts[middle] <= bounded {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        let line_offset = low.saturating_sub(1);
        if bounded < length && self.units[bounded] == 10 && bounded > 0 && self.units[bounded - 1] == 13 {
            return Position { line: line_offset + 2, column: 1, offset };
        }
        Position { line: line_offset + 1, column: bounded - self.line_starts[line_offset] + 1 + offset.saturating_sub(length), offset }
    }

    /// The text between two offsets.
    pub fn slice(&self, start: usize, end: usize) -> String {
        String::from_utf16_lossy(&self.units[start.min(self.units.len())..end.min(self.units.len())])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_assignments_blocks_and_bare_entries() {
        let document = Document::parse(b"a = { b = 1 c = \"two\" x y }\nrgb { 1 2 3 }\n");
        assert!(!document.has_errors);
        let entries = &document.root.entries;
        // `rgb { ... }` is a bare scalar followed by a block, as in the TypeScript parser.
        assert_eq!(entries.len(), 3);
        let a = &entries[0];
        assert_eq!(a.key(), Some("a"));
        let ValueRef::Block(block) = a.value() else { panic!("a block") };
        assert_eq!(block.entries.len(), 4);
        assert_eq!(block.entries[1].key(), Some("c"));
        assert!(matches!(&block.entries[2], Node::Scalar(s) if s.value == "x"));
    }

    #[test]
    fn reports_errors_and_positions() {
        assert!(Document::parse(b"a = { b = 1").has_errors);
        assert!(Document::parse(b"a = \"open").has_errors);
        let document = Document::parse(b"a = 1\nb = 2\n");
        assert_eq!(document.position(6), Position { line: 2, column: 1, offset: 6 });
        assert_eq!(document.position(10), Position { line: 2, column: 5, offset: 10 });
    }

    #[test]
    fn offsets_count_utf16_units_after_the_byte_order_mark() {
        let document = Document::parse("\u{FEFF}a = \"\u{1F600}\" b = 1".as_bytes());
        let Node::Assignment(b) = &document.root.entries[1] else { panic!("an assignment") };
        assert_eq!(b.start, 9);
    }
}
