//! The files of a request, read and parsed on first use.
//!
//! New in the port, adapted from no TypeScript file. The TypeScript analyzers received a scan
//! snapshot whose `ScannedFile`s carried their bytes and parsed them with `parseClausewitz`. The
//! engine receives the scan's file metadata only (as `tech.analyze` does), reads a file from its
//! absolute path when an analyzer first asks for it and refuses a file whose SHA-256 differs from
//! the scan. [`TextStore`] owns the decoded texts and [`Corpus`] borrows it for the parsed
//! documents, so the borrowed syntax trees never outlive their text.

use std::sync::OnceLock;

use hoi4_core::canonical::sha256_hex;
use hoi4_core::files::ScannedFile;
use hoi4_engine::symbol_index::reader::{EncodingLoss, decode, parse_clausewitz_detailed, windows_1252_loss};

use crate::model::SourceDocument;
use crate::pos::Positions;

pub struct TextEntry {
    pub text: String,
    pub byte_len: usize,
    pub loss: Option<EncodingLoss>,
}

/// The scanned files of one request and their decoded texts.
pub struct TextStore {
    files: Vec<ScannedFile>,
    texts: Vec<OnceLock<Result<TextEntry, String>>>,
}

impl TextStore {
    pub fn new(files: Vec<ScannedFile>) -> TextStore {
        let texts = files.iter().map(|_| OnceLock::new()).collect();
        TextStore { files, texts }
    }

    pub fn files(&self) -> &[ScannedFile] {
        &self.files
    }

    fn load(file: &ScannedFile) -> Result<TextEntry, String> {
        let bytes = if file.bytes.is_empty() {
            std::fs::read(&file.absolute_path).map_err(|error| format!("cannot read {}: {error}", file.display_path))?
        } else {
            file.bytes.clone()
        };
        if sha256_hex(&bytes) != file.sha256 {
            return Err(format!("{} changed since it was scanned", file.display_path));
        }
        let (text, lossy) = decode(&bytes);
        let loss = if lossy { windows_1252_loss(&bytes) } else { None };
        Ok(TextEntry { text: text.into_owned(), byte_len: bytes.len(), loss })
    }

    /// The decoded text of file `index`, read on first use.
    pub fn text(&self, index: usize) -> Result<&TextEntry, &str> {
        match self.texts[index].get_or_init(|| Self::load(&self.files[index])) {
            Ok(entry) => Ok(entry),
            Err(message) => Err(message.as_str()),
        }
    }
}

/// Parsed documents of a [`TextStore`], built on first use.
pub struct Corpus<'t> {
    store: &'t TextStore,
    documents: Vec<OnceLock<Option<SourceDocument<'t>>>>,
}

impl<'t> Corpus<'t> {
    pub fn new(store: &'t TextStore) -> Corpus<'t> {
        let documents = store.files.iter().map(|_| OnceLock::new()).collect();
        Corpus { store, documents }
    }

    pub fn store(&self) -> &'t TextStore {
        self.store
    }

    pub fn files(&self) -> &'t [ScannedFile] {
        &self.store.files
    }

    /// The parsed document of file `index`; `None` when the file cannot be read or has changed.
    pub fn document(&self, index: usize) -> Option<&SourceDocument<'t>> {
        self.documents[index]
            .get_or_init(|| {
                let store: &'t TextStore = self.store;
                let file = &store.files[index];
                let entry = store.text(index).ok()?;
                Some(SourceDocument {
                    path: &file.display_path,
                    root_kind: format!("{:?}", file.root_kind).to_lowercase(),
                    load_order: u64::from(file.load_order),
                    sha256: &file.sha256,
                    positions: Positions::new(&entry.text),
                    document: parse_clausewitz_detailed(&entry.text, entry.byte_len, entry.loss.as_ref()),
                    ast_index: Default::default(),
                })
            })
            .as_ref()
    }
}
