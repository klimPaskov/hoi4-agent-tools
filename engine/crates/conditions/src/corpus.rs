//! The files of a request, read and parsed on first use.
//!
//! New in the port, adapted from no TypeScript file. The TypeScript analyzers received a scan
//! snapshot whose `ScannedFile`s carried their bytes and parsed them with `parseClausewitz`. The
//! engine receives the scan's file metadata only (as `tech.analyze` does), reads a file from its
//! absolute path when an analyzer first asks for it and refuses a file whose SHA-256 differs from
//! the scan. [`TextStore`] owns the decoded texts and [`Corpus`] borrows it for the parsed
//! documents, so the borrowed syntax trees never outlive their text.
//!
//! A [`Corpus`] may also draw its texts and documents from a [`Provider`] (the resident engine's
//! [`crate::shared::Shared`] cache), which keeps them across requests, so a request for files the
//! engine has already read and parsed neither reads nor parses them again. A file that carries its
//! own bytes (an overlay or a test fixture) never goes through the provider.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// TEMP trace counters (nanoseconds), removed before the commit.
pub static TRACE_LOAD_NS: AtomicU64 = AtomicU64::new(0);
pub static TRACE_PARSE_NS: AtomicU64 = AtomicU64::new(0);
pub static TRACE_FILES_LOADED: AtomicU64 = AtomicU64::new(0);
pub static TRACE_BYTES_LOADED: AtomicU64 = AtomicU64::new(0);

use hoi4_core::canonical::sha256_hex;
use hoi4_core::files::ScannedFile;
use hoi4_engine::symbol_index::reader::{EncodingLoss, decode, parse_clausewitz_detailed, windows_1252_loss};

use crate::model::SourceDocument;
use crate::pos::Positions;

/// A decoded source text and what is known about the file it came from.
pub struct TextEntry {
    pub text: String,
    pub byte_len: usize,
    pub loss: Option<EncodingLoss>,
    /// The display path and SHA-256 of the file, owned so a cached document can borrow them.
    pub display_path: String,
    pub sha256: String,
    /// Whether the text holds an `@`, which marks a file with local constants.
    pub has_at: bool,
}

impl TextEntry {
    /// Reads `file` (its own bytes when it carries them), checks its SHA-256 against the scan and
    /// decodes it.
    pub fn load(file: &ScannedFile) -> Result<TextEntry, String> {
        let started = std::time::Instant::now();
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
        TRACE_LOAD_NS.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        TRACE_FILES_LOADED.fetch_add(1, Ordering::Relaxed);
        TRACE_BYTES_LOADED.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        let text = text.into_owned();
        let has_at = text.contains('@');
        Ok(TextEntry { text, byte_len: bytes.len(), loss, display_path: file.display_path.clone(), sha256: file.sha256.clone(), has_at })
    }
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

    /// The decoded text of file `index`, read on first use.
    pub fn text(&self, index: usize) -> Result<&TextEntry, &str> {
        match self.texts[index].get_or_init(|| TextEntry::load(&self.files[index])) {
            Ok(entry) => Ok(entry),
            Err(message) => Err(message.as_str()),
        }
    }
}

/// A keeper of decoded texts and parsed documents that outlives one request.
pub trait Provider<'t> {
    /// The decoded text of `file`, or why it cannot be read.
    fn text(&self, file: &ScannedFile) -> Result<&'t TextEntry, String>;
    /// The parsed document of `file`, `None` when it cannot be read or has changed.
    fn document(&self, file: &ScannedFile) -> Option<&'t SourceDocument<'t>>;
    /// Reads and parses the given files at once, in parallel, so later lookups only find them.
    fn prefetch(&self, files: &[&ScannedFile]);
}

/// Parsed documents of a [`TextStore`], built on first use.
pub struct Corpus<'t> {
    store: &'t TextStore,
    documents: Vec<OnceLock<Option<SourceDocument<'t>>>>,
    provider: Option<&'t dyn Provider<'t>>,
}

impl<'t> Corpus<'t> {
    pub fn new(store: &'t TextStore) -> Corpus<'t> {
        let documents = store.files.iter().map(|_| OnceLock::new()).collect();
        Corpus { store, documents, provider: None }
    }

    /// A corpus whose files without bytes of their own come from `provider`.
    pub fn with_provider(store: &'t TextStore, provider: Option<&'t dyn Provider<'t>>) -> Corpus<'t> {
        let documents = store.files.iter().map(|_| OnceLock::new()).collect();
        Corpus { store, documents, provider }
    }

    pub fn store(&self) -> &'t TextStore {
        self.store
    }

    pub fn files(&self) -> &'t [ScannedFile] {
        &self.store.files
    }

    fn provided(&self, index: usize) -> Option<&'t dyn Provider<'t>> {
        self.provider.filter(|_| self.store.files[index].bytes.is_empty())
    }

    /// The decoded text of file `index`; the error says why it cannot be read.
    pub fn text(&self, index: usize) -> Result<&TextEntry, String> {
        match self.provided(index) {
            Some(provider) => provider.text(&self.store.files[index]),
            None => self.store.text(index).map_err(str::to_string),
        }
    }

    /// Reads and parses the given files at once when a provider keeps them; without one the
    /// files are read and parsed on first use as before.
    pub fn prefetch(&self, indexes: &[usize]) {
        if let Some(provider) = self.provider {
            let files: Vec<&ScannedFile> = indexes.iter().map(|&index| &self.store.files[index]).filter(|file| file.bytes.is_empty()).collect();
            provider.prefetch(&files);
        }
    }

    /// The parsed document of file `index`; `None` when the file cannot be read or has changed.
    pub fn document(&self, index: usize) -> Option<&SourceDocument<'t>> {
        if let Some(provider) = self.provided(index) {
            return provider.document(&self.store.files[index]);
        }
        self.documents[index]
            .get_or_init(|| {
                let store: &'t TextStore = self.store;
                let file = &store.files[index];
                let entry = store.text(index).ok()?;
                Some(parse_document(entry, file))
            })
            .as_ref()
    }
}

/// The parsed document of a decoded text, borrowing it.
pub fn parse_document<'a>(entry: &'a TextEntry, file: &ScannedFile) -> SourceDocument<'a> {
    let started = std::time::Instant::now();
    let built = SourceDocument {
        path: &entry.display_path,
        root_kind: format!("{:?}", file.root_kind).to_lowercase(),
        load_order: u64::from(file.load_order),
        sha256: &entry.sha256,
        positions: Positions::new(&entry.text),
        document: parse_clausewitz_detailed(&entry.text, entry.byte_len, entry.loss.as_ref()),
        ast_index: Default::default(),
    };
    TRACE_PARSE_NS.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    built
}
