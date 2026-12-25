//! Reader helpers: the node accessors the TypeScript checks write inline (`assignmentsOf`,
//! `blockOf`, `scalarOf`, `field`).
//!
//! New in packet at5-health. The tree is the engine's TypeScript-semantics reader
//! (`hoi4_engine::symbol_index::reader`), so keys, values, offsets and diagnostics equal the
//! TypeScript parser's.

use std::borrow::Cow;

use hoi4_engine::symbol_index::reader::{self, Assignment, Block, Document, EncodingLoss, Entry, SourceDiagnostic, Value};

/// A decoded source file: its text and what is needed to parse it with diagnostics.
pub struct SourceText {
    pub text: String,
    byte_len: usize,
    loss: Option<EncodingLoss>,
}

impl SourceText {
    /// `decodeSource`.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let (text, lossy) = reader::decode(bytes);
        let loss = if lossy { reader::windows_1252_loss(bytes) } else { None };
        SourceText { text: text.into_owned(), byte_len: bytes.len(), loss }
    }

    /// `parseClausewitz`, keeping each diagnostic.
    pub fn parse(&self) -> Document<'_> {
        reader::parse_clausewitz_detailed(&self.text, self.byte_len, self.loss.as_ref())
    }
}

pub fn assignments<'b, 'a>(block: &'b Block<'a>) -> impl Iterator<Item = &'b Assignment<'a>> {
    block.assignments()
}

pub fn block_of<'b, 'a>(entry: &'b Assignment<'a>) -> Option<&'b Block<'a>> {
    match &entry.value {
        Value::Block(block) => Some(block),
        Value::Scalar(_) => None,
    }
}

pub fn scalar_of<'b>(entry: &'b Assignment<'_>) -> Option<&'b str> {
    match &entry.value {
        Value::Scalar(scalar) => Some(scalar.value.as_ref()),
        Value::Block(_) => None,
    }
}

/// The first assignment of `key`.
pub fn field<'b, 'a>(block: &'b Block<'a>, key: &str) -> Option<&'b Assignment<'a>> {
    block.assignments().find(|entry| entry.key.value == key)
}

/// The scalar value of the first assignment of `key`.
pub fn scalar_field<'b>(block: &'b Block<'_>, key: &str) -> Option<&'b str> {
    field(block, key).and_then(scalar_of)
}

/// The block of an assignment, or an empty block (`blockOf(entry) ?? { ...root, entries: [] }`).
pub fn empty_block<'a>() -> Block<'a> {
    Block::default()
}

/// Every assignment below `block`, at any depth, in document order (`descendants` of
/// `known-mistakes.ts`).
pub fn descendants<'b, 'a>(block: &'b Block<'a>) -> Vec<&'b Assignment<'a>> {
    let mut found = Vec::new();
    collect(block, &mut found);
    found
}

fn collect<'b, 'a>(block: &'b Block<'a>, found: &mut Vec<&'b Assignment<'a>>) {
    for entry in &block.entries {
        match entry {
            Entry::Assignment(assignment) => {
                found.push(assignment);
                if let Value::Block(inner) = &assignment.value {
                    collect(inner, found);
                }
            }
            Entry::Block(inner) => collect(inner, found),
            Entry::Scalar(_) => {}
        }
    }
}

/// The text of a diagnostic list entry for the `message` field of a finding.
pub fn diagnostic_message(diagnostic: &SourceDiagnostic) -> Cow<'_, str> {
    Cow::Borrowed(diagnostic.message.as_str())
}

/// A `Y.M.D` text of a date, for tests of detectors.
#[cfg(test)]
pub fn parse_text(text: &str) -> SourceText {
    SourceText::from_bytes(text.as_bytes())
}
