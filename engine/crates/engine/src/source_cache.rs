//! What the resident engine keeps about source files between calls.
//!
//! A tool that covers a whole mod reads and parses thousands of files and keeps a few facts of
//! each: its definitions, its localisation keys, its sprites. This cache keeps those facts, so the
//! next call reads only the files that changed. One value is kept per file and *step*: a step is a
//! named pure function of the file's bytes, such as `"ideas.load"`. A parsed tree is the value of
//! a step like any other, with a weight that says how large it is.
//!
//! A value is served only while the file has the size and times it had when it was read. A file
//! changed within [`RACY`] of being read can change again without its time moving, so it is read
//! once more and compared by content, as Git does for its index.
//!
//! The cache is off until [`SourceCache::set_budget`] gives it memory. `hoi4-engine serve` does;
//! the one-shot commands do not, because they end before a second call could use it.

use std::any::Any;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};

/// File systems keep times as coarse as two seconds (FAT).
const RACY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
    /// Unix only: moves even when a copy sets the old modification time again.
    changed: Option<(i64, i64)>,
    /// Elsewhere the creation time, which a file put in the place of another one has of its own.
    created: Option<SystemTime>,
}

impl Stamp {
    fn of(path: &Path) -> io::Result<Stamp> {
        let meta = fs::metadata(path)?;
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.ctime(), meta.ctime_nsec()))
        };
        #[cfg(not(unix))]
        let changed = None;
        let created = if cfg!(unix) { None } else { meta.created().ok() };
        Ok(Stamp { size: meta.len(), modified: meta.modified()?, changed, created })
    }

    /// Whether the file could have changed after this stamp without the stamp moving.
    fn racy_at(&self, read: SystemTime) -> bool {
        self.modified.checked_add(RACY).is_none_or(|settled| settled >= read)
    }
}

struct Entry {
    stamp: Stamp,
    racy: bool,
    content: [u8; 32],
    value: Arc<dyn Any + Send + Sync>,
    weight: usize,
    /// The request that used this entry last.
    request: u64,
}

#[derive(Default)]
struct Entries {
    by_step: HashMap<&'static str, HashMap<PathBuf, Entry>>,
    weight: usize,
    last_use: Option<Instant>,
}

/// Counts since the cache was made, for the benchmark and the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Values served without reading the file.
    pub hits: u64,
    /// Files read again whose content was the same.
    pub confirmed: u64,
    /// Values built from the file's bytes.
    pub built: u64,
    /// Built values that did not fit and were not kept.
    pub not_kept: u64,
}

#[derive(Default)]
pub struct SourceCache {
    entries: Mutex<Entries>,
    budget: AtomicUsize,
    request: AtomicU64,
    hits: AtomicU64,
    confirmed: AtomicU64,
    built: AtomicU64,
    not_kept: AtomicU64,
}

/// The cache of this process.
pub fn shared() -> &'static SourceCache {
    static SHARED: OnceLock<SourceCache> = OnceLock::new();
    SHARED.get_or_init(SourceCache::default)
}

impl SourceCache {
    pub fn with_budget(bytes: usize) -> SourceCache {
        let cache = SourceCache::default();
        cache.set_budget(bytes);
        cache
    }

    /// The most memory, by the steps' own weights, that the cache may hold. `0` turns it off.
    pub fn set_budget(&self, bytes: usize) {
        self.budget.store(bytes, Ordering::Relaxed);
        if bytes == 0 {
            *self.lock() = Entries::default();
        }
    }

    /// Marks the start of a request. Entries that neither the running nor the previous request
    /// used are the ones that make room.
    pub fn begin_request(&self) {
        self.request.fetch_add(1, Ordering::Relaxed);
    }

    /// Drops everything when nothing was used for `idle`. Returns whether it did.
    pub fn release_if_idle(&self, idle: Duration) -> bool {
        let mut entries = self.lock();
        if entries.last_use.is_none_or(|used| used.elapsed() < idle) {
            return false;
        }
        *entries = Entries::default();
        true
    }

    pub fn weight(&self) -> usize {
        self.lock().weight
    }

    pub fn counts(&self) -> Counts {
        Counts {
            hits: self.hits.load(Ordering::Relaxed),
            confirmed: self.confirmed.load(Ordering::Relaxed),
            built: self.built.load(Ordering::Relaxed),
            not_kept: self.not_kept.load(Ordering::Relaxed),
        }
    }

    /// The value of `step` for the file at `path`: kept from an earlier call, or `build` run on
    /// the file's bytes. `weigh` gives the memory the value holds.
    ///
    /// `build` must depend on the bytes and on nothing else. A step that also needs the path, the
    /// file's place in the load order or a setting returns facts without them, and the caller adds
    /// them. Two calls may build the same value at the same time; both get a correct one.
    pub fn get<T: Any + Send + Sync>(
        &self,
        step: &'static str,
        path: &Path,
        weigh: impl FnOnce(&T) -> usize,
        build: impl FnOnce(Vec<u8>) -> T,
    ) -> io::Result<Arc<T>> {
        let budget = self.budget.load(Ordering::Relaxed);
        if budget == 0 {
            return fs::read(path).map(|bytes| Arc::new(build(bytes)));
        }
        let before = match Stamp::of(path) {
            Ok(stamp) => stamp,
            Err(error) => {
                self.forget(step, path);
                return Err(error);
            }
        };
        if let Some(value) = self.settled::<T>(step, path, &before) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(value);
        }

        // Taken before the read: a write during the read then counts as racy or moves the stamp.
        let read_at = SystemTime::now();
        let bytes = fs::read(path)?;
        let content: [u8; 32] = Sha256::digest(&bytes).into();
        let stable = Stamp::of(path).is_ok_and(|after| after == before);
        if stable && let Some(value) = self.confirm::<T>(step, path, before, read_at, &content) {
            self.confirmed.fetch_add(1, Ordering::Relaxed);
            return Ok(value);
        }
        let value = Arc::new(build(bytes));
        self.built.fetch_add(1, Ordering::Relaxed);
        if stable {
            let entry = Entry {
                stamp: before,
                racy: before.racy_at(read_at),
                content,
                weight: weigh(&value),
                value: Arc::clone(&value) as Arc<dyn Any + Send + Sync>,
                request: self.request.load(Ordering::Relaxed),
            };
            self.keep(step, path, entry, budget);
        } else {
            // The file changed while it was read. This call answers from what it read, as a call
            // without a cache would, and the next call reads the file again.
            self.forget(step, path);
        }
        Ok(value)
    }

    /// [`SourceCache::get`] for a step that also depends on something besides the bytes, such as
    /// the file's relative path. `inputs` is a hash of that. A value kept for other inputs is
    /// built again.
    pub fn get_under<T: Any + Send + Sync>(
        &self,
        step: &'static str,
        path: &Path,
        inputs: u64,
        weigh: impl Fn(&T) -> usize,
        build: impl Fn(Vec<u8>) -> T,
    ) -> io::Result<Arc<(u64, T)>> {
        let get = || self.get(step, path, |kept: &(u64, T)| weigh(&kept.1), |bytes| (inputs, build(bytes)));
        let kept = get()?;
        if kept.0 == inputs {
            return Ok(kept);
        }
        self.forget(step, path);
        let kept = get()?;
        if kept.0 == inputs {
            return Ok(kept);
        }
        // Another call put its own value there in between.
        fs::read(path).map(|bytes| Arc::new((inputs, build(bytes))))
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        // Every change below leaves the entries usable, so a panic elsewhere does not spoil them.
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn settled<T: Any + Send + Sync>(&self, step: &'static str, path: &Path, stamp: &Stamp) -> Option<Arc<T>> {
        let mut entries = self.lock();
        entries.last_use = Some(Instant::now());
        let entry = entries.by_step.get_mut(step)?.get_mut(path)?;
        if entry.racy || entry.stamp != *stamp {
            return None;
        }
        entry.request = self.request.load(Ordering::Relaxed);
        Arc::clone(&entry.value).downcast().ok()
    }

    /// The kept value when the file's content is what it was built from, with its new stamp.
    fn confirm<T: Any + Send + Sync>(&self, step: &'static str, path: &Path, stamp: Stamp, read_at: SystemTime, content: &[u8; 32]) -> Option<Arc<T>> {
        let mut entries = self.lock();
        let entry = entries.by_step.get_mut(step)?.get_mut(path)?;
        if entry.content != *content {
            return None;
        }
        entry.stamp = stamp;
        entry.racy = stamp.racy_at(read_at);
        entry.request = self.request.load(Ordering::Relaxed);
        Arc::clone(&entry.value).downcast().ok()
    }

    fn forget(&self, step: &'static str, path: &Path) {
        let mut entries = self.lock();
        let removed = entries.by_step.get_mut(step).and_then(|files| files.remove(path));
        entries.weight -= removed.map_or(0, |entry| entry.weight);
    }

    /// Keeps `entry` when it fits, dropping entries the last two requests did not use. A working
    /// set larger than the budget therefore keeps what it has instead of evicting each file just
    /// before the next call needs it.
    fn keep(&self, step: &'static str, path: &Path, entry: Entry, budget: usize) {
        let mut entries = self.lock();
        let replaced = entries.by_step.get_mut(step).and_then(|files| files.remove(path));
        entries.weight -= replaced.map_or(0, |old| old.weight);
        if entries.weight.saturating_add(entry.weight) > budget {
            let oldest = entry.request.saturating_sub(1);
            let mut freed = 0;
            for files in entries.by_step.values_mut() {
                files.retain(|_, kept| {
                    let used = kept.request >= oldest;
                    freed += if used { 0 } else { kept.weight };
                    used
                });
            }
            entries.weight -= freed;
        }
        if entries.weight.saturating_add(entry.weight) > budget {
            self.not_kept.fetch_add(1, Ordering::Relaxed);
            return;
        }
        entries.weight += entry.weight;
        entries.by_step.entry(step).or_default().insert(path.to_path_buf(), entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let path = std::env::temp_dir().join(format!("hoi4-source-cache-{}-{name}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Folder(path)
        }

        /// Writes a file whose modification time is `age` in the past.
        fn write(&self, name: &str, text: &str, age: Duration) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, text).unwrap();
            File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - age).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const OLD: Duration = Duration::from_secs(3600);

    fn text(cache: &SourceCache, path: &Path) -> String {
        cache.get("text", path, String::len, |bytes| String::from_utf8(bytes).unwrap()).unwrap().as_ref().clone()
    }

    #[test]
    fn a_second_call_does_not_read_the_file() {
        let folder = Folder::new("hit");
        let path = folder.write("a.txt", "a = 1", OLD);
        let cache = SourceCache::with_budget(1000);
        assert_eq!(text(&cache, &path), "a = 1");
        assert_eq!(text(&cache, &path), "a = 1");
        assert_eq!(cache.counts(), Counts { hits: 1, built: 1, ..Counts::default() });
    }

    #[test]
    fn an_edit_is_never_served_stale() {
        let folder = Folder::new("edit");
        let path = folder.write("a.txt", "a = 1", OLD);
        let cache = SourceCache::with_budget(1000);
        assert_eq!(text(&cache, &path), "a = 1");
        // The same size, and only the time differs.
        folder.write("a.txt", "a = 2", OLD / 2);
        assert_eq!(text(&cache, &path), "a = 2");
        assert_eq!(cache.weight(), 5);
    }

    #[test]
    fn a_fresh_file_is_compared_by_content_even_when_its_stamp_stands_still() {
        let folder = Folder::new("racy");
        let path = folder.write("a.txt", "a = 1", Duration::ZERO);
        let stamp = fs::metadata(&path).unwrap().modified().unwrap();
        let cache = SourceCache::with_budget(1000);
        assert_eq!(text(&cache, &path), "a = 1");
        assert_eq!(text(&cache, &path), "a = 1");
        assert_eq!(cache.counts().confirmed, 1);
        fs::write(&path, "a = 2").unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
        assert_eq!(text(&cache, &path), "a = 2");
    }

    #[test]
    fn a_deleted_file_is_an_error_and_frees_its_memory() {
        let folder = Folder::new("deleted");
        let path = folder.write("a.txt", "a = 1", OLD);
        let cache = SourceCache::with_budget(1000);
        text(&cache, &path);
        fs::remove_file(&path).unwrap();
        assert!(cache.get("text", &path, String::len, |_| String::new()).is_err());
        assert_eq!(cache.weight(), 0);
    }

    #[test]
    fn two_steps_on_one_file_do_not_mix() {
        let folder = Folder::new("steps");
        let path = folder.write("a.txt", "a = 1", OLD);
        let cache = SourceCache::with_budget(1000);
        assert_eq!(text(&cache, &path), "a = 1");
        assert_eq!(*cache.get("length", &path, |_: &usize| 8, |bytes| bytes.len()).unwrap(), 5);
        assert_eq!(text(&cache, &path), "a = 1");
    }

    #[test]
    fn a_working_set_over_the_budget_keeps_what_fits() {
        let folder = Folder::new("large");
        let paths: Vec<PathBuf> = (0..10).map(|i| folder.write(&format!("{i}.txt"), "12345", OLD)).collect();
        let cache = SourceCache::with_budget(30);
        for _ in 0..3 {
            cache.begin_request();
            for path in &paths {
                text(&cache, path);
            }
            assert_eq!(cache.weight(), 30);
        }
        assert_eq!(cache.counts().hits, 12, "six files stay for the second and the third request");
    }

    #[test]
    fn what_two_requests_did_not_use_makes_room() {
        let folder = Folder::new("room");
        let first = folder.write("first.txt", "12345", OLD);
        let second = folder.write("second.txt", "67890", OLD);
        let cache = SourceCache::with_budget(5);
        cache.begin_request();
        text(&cache, &first);
        cache.begin_request();
        text(&cache, &second);
        cache.begin_request();
        text(&cache, &second);
        text(&cache, &second);
        assert_eq!(cache.counts().hits, 1);
        assert_eq!(cache.weight(), 5);
    }

    #[test]
    fn an_idle_cache_is_released_and_a_cache_without_budget_keeps_nothing() {
        let folder = Folder::new("idle");
        let path = folder.write("a.txt", "a = 1", OLD);
        let cache = SourceCache::with_budget(1000);
        text(&cache, &path);
        assert!(!cache.release_if_idle(Duration::from_secs(3600)));
        assert!(cache.release_if_idle(Duration::ZERO));
        assert_eq!(cache.weight(), 0);
        let off = SourceCache::default();
        assert_eq!(text(&off, &path), "a = 1");
        assert_eq!(off.weight(), 0);
    }

    #[test]
    fn many_threads_get_the_same_correct_values() {
        let folder = Folder::new("threads");
        let paths: Vec<PathBuf> = (0..20).map(|i| folder.write(&format!("{i}.txt"), &format!("v = {i}"), OLD)).collect();
        let cache = SourceCache::with_budget(10_000);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for (i, path) in paths.iter().enumerate() {
                        assert_eq!(text(&cache, path), format!("v = {i}"));
                    }
                });
            }
        });
        assert_eq!(cache.weight(), paths.iter().map(|path| fs::metadata(path).unwrap().len() as usize).sum::<usize>());
    }
}
