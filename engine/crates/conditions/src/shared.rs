//! The resident engine's cache of decoded texts and parsed documents.
//!
//! New in the port, adapted from no TypeScript file. Every probability and decision operation
//! used to read, hash, decode and parse the whole scan again, so a run of many calls on one scan
//! paid for the parse each time (a call on a 950-file mod cost about a second before it evaluated
//! anything). This cache keeps the decoded text and the parsed document of a file between calls,
//! keyed by the file's path, root, load order, size, modification time and SHA-256, which the
//! request's scan already carries. A file whose content changes has a new SHA-256 and so a new
//! entry, and a hit never reads the disk: the cached text is the content with that SHA-256.
//!
//! A parsed document borrows its text, and the workspace forbids `unsafe`, so the cache cannot hold
//! both in one value. Instead one worker thread owns two arenas (the texts, then the documents that
//! borrow them) for a "generation", and every job runs on that thread against a [`Shared`] view of
//! them. When a generation's estimated memory passes the budget the worker drops both arenas after
//! the running job and starts an empty generation, so memory stays bounded and a long session
//! cannot grow it without limit. `HOI4_ENGINE_CORPUS_CACHE_MB` sets the budget (default
//! [`DEFAULT_BUDGET_MB`]); `0` keeps nothing between calls.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::OnceLock;
use std::sync::mpsc;

use hoi4_core::files::{RootKind, ScannedFile};
use rayon::prelude::*;
use typed_arena::Arena;

use crate::corpus::{Provider, TextEntry, parse_document};
use crate::model::SourceDocument;

/// The default memory budget of one generation, in megabytes of estimated memory.
pub const DEFAULT_BUDGET_MB: usize = 1536;
/// A parsed document holds about this many times the bytes of its text (measured on the shipped
/// game and the benchmark mods).
const DOCUMENT_FACTOR: usize = 8;
const BUDGET_ENV: &str = "HOI4_ENGINE_CORPUS_CACHE_MB";
const WORKER_STACK_BYTES: usize = 256 << 20;
const POOL_STACK_BYTES: usize = 32 << 20;

/// What identifies the content of a scanned file.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    absolute_path: String,
    display_path: String,
    root_kind: RootKind,
    load_order: u32,
    size: u64,
    modified_ms: u64,
    sha256: String,
}

impl Key {
    fn of(file: &ScannedFile) -> Key {
        Key {
            absolute_path: file.absolute_path.clone(),
            display_path: file.display_path.clone(),
            root_kind: file.root_kind,
            load_order: file.load_order,
            size: file.size,
            modified_ms: file.modified_ms,
            sha256: file.sha256.clone(),
        }
    }
}

#[derive(Clone, Copy)]
struct Slot<'a> {
    text: &'a TextEntry,
    document: Option<&'a SourceDocument<'a>>,
}

/// One generation of the cache. Only the worker thread touches it.
pub struct Shared<'a> {
    texts: &'a Arena<TextEntry>,
    documents: &'a Arena<SourceDocument<'a>>,
    slots: RefCell<HashMap<Key, Slot<'a>>>,
    weight: Cell<usize>,
    pool: &'static rayon::ThreadPool,
}

fn pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .stack_size(POOL_STACK_BYTES)
            .thread_name(|index| format!("corpus-parse-{index}"))
            .build()
            .expect("the corpus parse pool starts")
    })
}

impl<'a> Shared<'a> {
    fn new(texts: &'a Arena<TextEntry>, documents: &'a Arena<SourceDocument<'a>>) -> Shared<'a> {
        Shared { texts, documents, slots: RefCell::new(HashMap::new()), weight: Cell::new(0), pool: pool() }
    }

    /// Estimated bytes this generation holds.
    pub fn weight(&self) -> usize {
        self.weight.get()
    }

    fn insert_text(&self, key: Key, entry: TextEntry) -> &'a TextEntry {
        self.weight.set(self.weight.get() + entry.byte_len + entry.text.len());
        let text: &'a TextEntry = self.texts.alloc(entry);
        self.slots.borrow_mut().insert(key, Slot { text, document: None });
        text
    }

    fn insert_document(&self, key: &Key, text: &TextEntry, document: SourceDocument<'a>) -> &'a SourceDocument<'a> {
        self.weight.set(self.weight.get() + text.byte_len * DOCUMENT_FACTOR);
        let document: &'a SourceDocument<'a> = self.documents.alloc(document);
        if let Some(slot) = self.slots.borrow_mut().get_mut(key) {
            slot.document = Some(document);
        }
        document
    }

    fn lookup_text(&self, file: &ScannedFile) -> Result<&'a TextEntry, String> {
        let key = Key::of(file);
        let known = self.slots.borrow().get(&key).copied();
        match known {
            Some(slot) => Ok(slot.text),
            None => Ok(self.insert_text(key, TextEntry::load(file)?)),
        }
    }

    fn lookup_document(&self, file: &ScannedFile) -> Option<&'a SourceDocument<'a>> {
        let key = Key::of(file);
        let known = self.slots.borrow().get(&key).copied();
        let slot = match known {
            Some(slot) => slot,
            None => Slot { text: self.insert_text(key.clone(), TextEntry::load(file).ok()?), document: None },
        };
        match slot.document {
            Some(document) => Some(document),
            None => Some(self.insert_document(&key, slot.text, parse_document(slot.text, file))),
        }
    }

    /// Loads and parses what the cache lacks of `files`, in parallel.
    fn fill(&self, files: &[&ScannedFile]) {
        let mut seen: HashSet<Key> = HashSet::new();
        let mut unloaded: Vec<(Key, &ScannedFile)> = Vec::new();
        let mut unparsed: Vec<(Key, &ScannedFile)> = Vec::new();
        {
            let slots = self.slots.borrow();
            for &file in files {
                let key = Key::of(file);
                if !seen.insert(key.clone()) {
                    continue;
                }
                match slots.get(&key) {
                    None => {
                        unloaded.push((key.clone(), file));
                        unparsed.push((key, file));
                    }
                    Some(slot) if slot.document.is_none() => unparsed.push((key, file)),
                    Some(_) => {}
                }
            }
        }
        if !unloaded.is_empty() {
            let loaded: Vec<Result<TextEntry, String>> = self.pool.install(|| unloaded.par_iter().map(|(_, file)| TextEntry::load(file)).collect());
            for ((key, _), entry) in unloaded.into_iter().zip(loaded) {
                if let Ok(entry) = entry {
                    self.insert_text(key, entry);
                }
            }
        }
        let ready: Vec<(Key, &'a TextEntry, &ScannedFile)> = {
            let slots = self.slots.borrow();
            unparsed.into_iter().filter_map(|(key, file)| slots.get(&key).map(|slot| (key, slot.text, file))).collect()
        };
        if !ready.is_empty() {
            let parsed: Vec<SourceDocument<'a>> = self.pool.install(|| ready.par_iter().map(|(_, text, file)| parse_document(*text, file)).collect());
            for ((key, text, _), document) in ready.into_iter().zip(parsed) {
                self.insert_document(&key, text, document);
            }
        }
    }
}

impl<'a: 't, 't> Provider<'t> for Shared<'a> {
    fn text(&self, file: &ScannedFile) -> Result<&'t TextEntry, String> {
        self.lookup_text(file)
    }

    fn document(&self, file: &ScannedFile) -> Option<&'t SourceDocument<'t>> {
        self.lookup_document(file)
    }

    fn prefetch(&self, files: &[&ScannedFile]) {
        self.fill(files);
    }
}

type Job = Box<dyn for<'a> FnOnce(&'a Shared<'a>) + Send>;

fn budget_bytes() -> usize {
    let megabytes = std::env::var(BUDGET_ENV).ok().and_then(|value| value.trim().parse::<usize>().ok()).unwrap_or(DEFAULT_BUDGET_MB);
    megabytes.saturating_mul(1 << 20)
}

/// Serves jobs, one generation of the cache at a time, until the senders are gone.
fn serve(jobs: mpsc::Receiver<Job>) {
    let budget = budget_bytes();
    loop {
        let texts = Arena::new();
        let documents = Arena::new();
        let shared = Shared::new(&texts, &documents);
        loop {
            let Ok(job) = jobs.recv() else { return };
            job(&shared);
            if shared.weight() >= budget {
                break;
            }
        }
    }
}

fn worker() -> &'static mpsc::Sender<Job> {
    static WORKER: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("corpus-cache".to_string())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || serve(receiver))
            .expect("the corpus cache worker starts");
        sender
    })
}

/// Runs `job` on the cache worker against the current generation and returns its result. A panic
/// in the job comes back to the caller and leaves the worker running. With a budget of `0` the job
/// runs on a generation of its own that ends with it.
pub fn with_shared<R: Send + 'static>(job: impl for<'a> FnOnce(&'a Shared<'a>) -> R + Send + 'static) -> R {
    if budget_bytes() == 0 {
        let texts = Arena::new();
        let documents = Arena::new();
        let shared = Shared::new(&texts, &documents);
        return job(&shared);
    }
    let (reply, answer) = mpsc::channel();
    let boxed: Job = Box::new(move |shared| {
        let outcome = catch_unwind(AssertUnwindSafe(|| job(shared)));
        let _ = reply.send(outcome);
    });
    worker().send(boxed).expect("the corpus cache worker is running");
    match answer.recv().expect("the corpus cache worker answers") {
        Ok(result) => result,
        Err(panic) => resume_unwind(panic),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus::{Corpus, TextStore};
    use hoi4_core::canonical::sha256_hex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn on_disk(name: &str, text: &str) -> (ScannedFile, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!("hoi4-shared-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("a.txt");
        std::fs::write(&path, text).unwrap();
        let bytes = text.as_bytes();
        let file = ScannedFile {
            absolute_path: path.to_string_lossy().into_owned(),
            display_path: format!("mod:{name}/a.txt"),
            relative_path: format!("{name}/a.txt"),
            root_kind: RootKind::Mod,
            load_order: 1,
            size: bytes.len() as u64,
            modified_ms: 7,
            sha256: sha256_hex(bytes),
            bytes: Vec::new(),
            shadowed_by: None,
        };
        (file, directory)
    }

    #[test]
    fn a_second_request_reuses_the_parsed_document_without_reading_the_file() {
        let (file, directory) = on_disk("reuse", "a = { b = 1 }");
        let seen = std::sync::Arc::new(AtomicUsize::new(0));
        let mut addresses = Vec::new();
        for round in 0..2 {
            let files = vec![file.clone()];
            if round == 1 {
                // The file is gone, but its content with this SHA-256 is cached.
                std::fs::remove_dir_all(&directory).unwrap();
            }
            let seen = seen.clone();
            let address = with_shared(move |shared| {
                let store = TextStore::new(files);
                let provider: &dyn Provider<'_> = shared;
                let corpus = Corpus::with_provider(&store, Some(provider));
                let document = corpus.document(0).expect("the document is cached or parsed");
                assert_eq!(document.path, "mod:reuse/a.txt");
                assert!(corpus.text(0).unwrap().text.contains("b = 1"));
                seen.fetch_add(1, Ordering::SeqCst);
                std::ptr::from_ref(document) as usize
            });
            addresses.push(address);
        }
        assert_eq!(seen.load(Ordering::SeqCst), 2);
        assert_eq!(addresses[0], addresses[1], "the same parsed document answers both requests");
    }

    #[test]
    fn a_changed_file_is_a_new_entry_and_a_wrong_hash_is_refused() {
        let (mut file, directory) = on_disk("changed", "x = 1");
        file.sha256 = sha256_hex(b"something else");
        let outcome = with_shared(move |shared| {
            let store = TextStore::new(vec![file]);
            let provider: &dyn Provider<'_> = shared;
            let corpus = Corpus::with_provider(&store, Some(provider));
            (corpus.document(0).is_none(), corpus.text(0).err())
        });
        assert!(outcome.0);
        assert!(outcome.1.unwrap().contains("changed since it was scanned"));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn prefetch_parses_many_files_and_a_panic_does_not_stop_the_worker() {
        let directory = std::env::temp_dir().join(format!("hoi4-shared-{}-many", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let files: Vec<ScannedFile> = (0..40)
            .map(|index| {
                let text = format!("item_{index} = {{ weight = {index} }}");
                let path = directory.join(format!("f{index}.txt"));
                std::fs::write(&path, &text).unwrap();
                ScannedFile {
                    absolute_path: path.to_string_lossy().into_owned(),
                    display_path: format!("mod:many/f{index}.txt"),
                    relative_path: format!("many/f{index}.txt"),
                    root_kind: RootKind::Mod,
                    load_order: 1,
                    size: text.len() as u64,
                    modified_ms: 1,
                    sha256: sha256_hex(text.as_bytes()),
                    bytes: Vec::new(),
                    shadowed_by: None,
                }
            })
            .collect();
        let parsed = with_shared(move |shared| {
            let store = TextStore::new(files);
            let provider: &dyn Provider<'_> = shared;
            let corpus = Corpus::with_provider(&store, Some(provider));
            corpus.prefetch(&(0..40).collect::<Vec<_>>());
            (0..40).filter(|&index| corpus.document(index).is_some()).count()
        });
        assert_eq!(parsed, 40);
        let panicked = std::panic::catch_unwind(|| with_shared(|_| -> usize { panic!("a job fails") }));
        assert!(panicked.is_err());
        assert_eq!(with_shared(|_| 5usize), 5);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
