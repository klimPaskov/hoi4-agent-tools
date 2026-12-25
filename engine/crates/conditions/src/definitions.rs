//! Source-linked definitions the evaluators share: script constants, local `@` constants, MTTH
//! variables and scripted triggers.
//!
//! Ported from `src/hoi4_agent_tools/core/clausewitz-evaluation.ts` (`ClausewitzEvaluationDefinitions`
//! and `ClausewitzDefinition`), commit `a21e67d8`. The definitions borrow the parsed documents of a
//! [`Corpus`], so they live no longer than it. A file's bytes are not part of the scan the engine
//! receives; the `@` test of the TypeScript (`bytes.includes(0x40)`) reads the decoded text instead.
//! The TypeScript cached one result per scan snapshot in a `WeakMap`; here the caller builds the
//! definitions once per request. Maps keep insertion order, as a JavaScript `Map` does.

use hoi4_core::canonical::compare_code_units;
use hoi4_core::files::ScannedFile;
use hoi4_engine::symbol_index::reader::{Assignment, Block, Value};
use indexmap::IndexMap;

use crate::corpus::Corpus;
use crate::model::SourceDocument;

/// `ClausewitzDefinition<T>`: where a definition came from and its value.
pub struct Definition<'a, T> {
    pub id: String,
    pub value: T,
    pub node: &'a Assignment<'a>,
    pub file: &'a ScannedFile,
    pub document: &'a SourceDocument<'a>,
}

pub type DefinitionMap<'a, T> = IndexMap<String, Definition<'a, T>>;

/// `ClausewitzEvaluationDefinitions`.
#[derive(Default)]
pub struct Definitions<'a> {
    pub script_constants: DefinitionMap<'a, String>,
    pub mtth_variables: DefinitionMap<'a, &'a Block<'a>>,
    pub scripted_triggers: DefinitionMap<'a, &'a Block<'a>>,
    /// Keyed by the display path of the file that declares the `@name` constants.
    pub local_constants: IndexMap<String, DefinitionMap<'a, String>>,
}

/// The active `.txt` files under `prefix` (lower case, forward slashes), in load order, then
/// display path order.
fn active_text_files(files: &[ScannedFile], prefix: &str) -> Vec<usize> {
    let mut indexes: Vec<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            file.shadowed_by.is_none()
                && file.relative_path.replace('\\', "/").to_lowercase().starts_with(prefix)
                && file.relative_path.to_lowercase().ends_with(".txt")
        })
        .map(|(index, _)| index)
        .collect();
    indexes.sort_by(|&left, &right| {
        files[left].load_order.cmp(&files[right].load_order).then_with(|| compare_code_units(&files[left].display_path, &files[right].display_path))
    });
    indexes
}

fn flatten_constants<'a>(block: &'a Block<'a>, prefix: &str, output: &mut DefinitionMap<'a, String>, file: &'a ScannedFile, document: &'a SourceDocument<'a>) {
    for assignment in block.assignments() {
        if assignment.key.value == "schema" {
            continue;
        }
        let id = if prefix.is_empty() { assignment.key.value.to_string() } else { format!("{prefix}.{}", assignment.key.value) };
        match &assignment.value {
            Value::Scalar(scalar) => {
                output.insert(id.clone(), Definition { id, value: scalar.value.to_string(), node: assignment, file, document });
            }
            Value::Block(child) => flatten_constants(child, &id, output, file, document),
        }
    }
}

impl<'a> Definitions<'a> {
    /// No definitions: the TypeScript `new ClausewitzEvaluationDefinitions()`.
    pub fn empty() -> Self {
        Self::default()
    }

    /// `ClausewitzEvaluationDefinitions.build`: every active file of the corpus. A file that cannot
    /// be read or has changed since the scan is skipped.
    pub fn build<'t: 'a>(corpus: &'a Corpus<'t>) -> Definitions<'a> {
        let files: &'a [ScannedFile] = corpus.files();
        let mut result = Definitions::empty();
        let with_locals: Vec<usize> = files
            .iter()
            .enumerate()
            .filter(|(index, file)| {
                file.shadowed_by.is_none() && file.relative_path.to_lowercase().ends_with(".txt") && corpus.text(*index).is_ok_and(|entry| entry.has_at)
            })
            .map(|(index, _)| index)
            .collect();
        let mut needed = with_locals.clone();
        for prefix in ["common/script_constants/", "common/mtth/", "common/scripted_triggers/"] {
            needed.extend(active_text_files(files, prefix));
        }
        corpus.prefetch(&needed);
        for index in with_locals {
            let file = &files[index];
            let Some(document) = corpus.document(index) else { continue };
            let document: &'a SourceDocument<'a> = document;
            let mut locals: DefinitionMap<'a, String> = IndexMap::new();
            for assignment in document.document.root.assignments() {
                let Value::Scalar(scalar) = &assignment.value else { continue };
                if !assignment.key.value.starts_with('@') {
                    continue;
                }
                let id = assignment.key.value.to_string();
                locals.insert(id.clone(), Definition { id, value: scalar.value.to_string(), node: assignment, file, document });
            }
            if !locals.is_empty() {
                result.local_constants.insert(file.display_path.clone(), locals);
            }
        }
        for index in active_text_files(files, "common/script_constants/") {
            let Some(document) = corpus.document(index) else { continue };
            let document: &'a SourceDocument<'a> = document;
            flatten_constants(&document.document.root, "", &mut result.script_constants, &files[index], document);
        }
        for index in active_text_files(files, "common/mtth/") {
            let Some(document) = corpus.document(index) else { continue };
            let document: &'a SourceDocument<'a> = document;
            for assignment in document.document.root.assignments() {
                let Value::Block(block) = &assignment.value else { continue };
                if assignment.key.value.starts_with('@') {
                    continue;
                }
                let id = assignment.key.value.to_string();
                result.mtth_variables.insert(id.clone(), Definition { id, value: block, node: assignment, file: &files[index], document });
            }
        }
        for index in active_text_files(files, "common/scripted_triggers/") {
            let Some(document) = corpus.document(index) else { continue };
            let document: &'a SourceDocument<'a> = document;
            for assignment in document.document.root.assignments() {
                let Value::Block(block) = &assignment.value else { continue };
                let id = assignment.key.value.to_string();
                result.scripted_triggers.insert(id.clone(), Definition { id, value: block, node: assignment, file: &files[index], document });
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus::TextStore;
    use hoi4_core::canonical::sha256_hex;
    use hoi4_core::files::RootKind;

    pub(crate) fn file(relative_path: &str, load_order: u32, shadowed_by: Option<&str>, text: &str) -> ScannedFile {
        let bytes = text.as_bytes().to_vec();
        ScannedFile {
            absolute_path: format!("/fixture/{relative_path}"),
            display_path: format!("fixture:{relative_path}"),
            relative_path: relative_path.to_string(),
            root_kind: RootKind::Fixture,
            load_order,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: sha256_hex(&bytes),
            bytes,
            shadowed_by: shadowed_by.map(str::to_string),
        }
    }

    #[test]
    fn builds_constants_triggers_and_mtth_from_active_files_only() {
        let store = TextStore::new(vec![
            file("common/script_constants/a.txt", 0, None, "schema = 1 thresholds = { limit = 10 next = constant:thresholds.limit } flat = 3"),
            file("common/script_constants/b.txt", 1, None, "flat = 4"),
            file("common/script_constants/hidden.txt", 2, Some("fixture:x"), "flat = 99 hidden = 1"),
            file("common/script_constants/readme.md", 0, None, "ignored = 1"),
            file("common/scripted_triggers/t.txt", 0, None, "@local = 7 gate = { always = yes } @not_block = 1 plain = yes"),
            file("common\\scripted_triggers\\u.txt", 0, None, "other = { always = no }"),
            file("common/mtth/m.txt", 0, None, "@c = 1 wait = { base = 5 } scalar = 2"),
            file("events/e.txt", 0, None, "@ev = 12"),
            file("events/none.txt", 0, None, "x = 1"),
        ]);
        let corpus = Corpus::new(&store);
        let definitions = Definitions::build(&corpus);
        let constants: Vec<(&str, &str)> = definitions.script_constants.iter().map(|(k, v)| (k.as_str(), v.value.as_str())).collect();
        // Later files replace an earlier value in place; `schema` and shadowed files are skipped.
        assert_eq!(constants, [("thresholds.limit", "10"), ("thresholds.next", "constant:thresholds.limit"), ("flat", "4")]);
        assert_eq!(definitions.scripted_triggers.keys().map(String::as_str).collect::<Vec<_>>(), ["gate", "other"]);
        assert_eq!(definitions.mtth_variables.keys().map(String::as_str).collect::<Vec<_>>(), ["wait"]);
        let gate = &definitions.scripted_triggers["gate"];
        assert_eq!(
            (gate.id.as_str(), gate.file.display_path.as_str(), gate.document.path),
            ("gate", "fixture:common/scripted_triggers/t.txt", "fixture:common/scripted_triggers/t.txt")
        );
        assert_eq!(gate.node.key.value, "gate");
        let locals: Vec<(&str, usize)> = definitions.local_constants.iter().map(|(path, map)| (path.as_str(), map.len())).collect();
        assert_eq!(locals, [("fixture:common/scripted_triggers/t.txt", 2), ("fixture:common/mtth/m.txt", 1), ("fixture:events/e.txt", 1)]);
        assert_eq!(definitions.local_constants["fixture:events/e.txt"]["@ev"].value, "12");
    }

    #[test]
    fn orders_files_by_load_order_then_display_path() {
        let files = vec![
            file("common/mtth/z.txt", 1, None, "later = { base = 1 }"),
            file("common/mtth/b.txt", 0, None, "same = { base = 2 }"),
            file("common/mtth/a.txt", 0, None, "same = { base = 3 } first = { base = 3 }"),
        ];
        assert_eq!(active_text_files(&files, "common/mtth/"), [2, 1, 0]);
        let store = TextStore::new(files);
        let corpus = Corpus::new(&store);
        let definitions = Definitions::build(&corpus);
        // `a.txt` is read first, so `b.txt` replaces `same` but keeps its position.
        assert_eq!(definitions.mtth_variables.keys().map(String::as_str).collect::<Vec<_>>(), ["same", "first", "later"]);
        assert_eq!(definitions.mtth_variables["same"].file.display_path, "fixture:common/mtth/b.txt");
    }

    #[test]
    fn skips_a_file_that_changed_since_the_scan() {
        let mut changed = file("common/scripted_triggers/t.txt", 0, None, "gate = { always = yes }");
        changed.bytes = b"gate = { always = no }".to_vec();
        let store = TextStore::new(vec![changed]);
        let corpus = Corpus::new(&store);
        assert!(Definitions::build(&corpus).scripted_triggers.is_empty());
    }
}
