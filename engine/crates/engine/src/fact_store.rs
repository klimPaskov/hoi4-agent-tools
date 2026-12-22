//! Facts about source files, kept on disk for every engine of this user (ADR 0095).
//!
//! A tool that covers a whole mod reads and parses thousands of files and keeps a few facts of
//! each, such as its definitions. [`FactStore::facts`] keeps those facts in one *pack* per step
//! and source root, so the next call, in this process or another, reads only the files that
//! changed. Nothing stays in memory between calls.
//!
//! A *step* is a named pure function of a file's bytes. Its facts are kept with the size and times
//! the file had, and with the SHA-256 of what was read. A file changed within [`RACY`] of being
//! read can change again without its times moving, so it is read once more and compared by content,
//! as Git does for its index.
//!
//! A pack is a cache and never a source. One that is missing, damaged, written by another build or
//! refused by the file system means the files are read again, and the answer is the same.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// File systems keep times as coarse as two seconds (FAT).
const RACY: Duration = Duration::from_secs(2);
const EXTENSION: &str = "facts";
/// Packs nobody wrote for this long are removed: their build or their mod is gone, or they cost
/// one rebuild.
pub const KEEP_FOR: Duration = Duration::from_secs(30 * 24 * 3600);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    modified: (u64, u32),
    /// Unix only: moves even when a copy sets the old modification time again.
    changed: Option<(i64, i64)>,
}

fn since_epoch(time: SystemTime) -> io::Result<(u64, u32)> {
    let since = time.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    Ok((since.as_secs(), since.subsec_nanos()))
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
        Ok(Stamp { size: meta.len(), modified: since_epoch(meta.modified()?)?, changed })
    }

    /// Whether the file could have changed after a read at `read` without this stamp moving.
    fn racy_at(&self, read: SystemTime) -> bool {
        let modified = Duration::new(self.modified.0, self.modified.1);
        read.duration_since(UNIX_EPOCH).map_or(true, |read| modified + RACY >= read)
    }
}

#[derive(Serialize, Deserialize)]
struct Kept<T> {
    stamp: Stamp,
    racy: bool,
    content: String,
    facts: T,
}

/// What one call did, for the benchmark and the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Files answered without reading them.
    pub kept: usize,
    /// Files read again whose content was the same.
    pub confirmed: usize,
    /// Files read and parsed.
    pub built: usize,
    /// Whether the pack was written.
    pub written: bool,
}

/// The facts of each requested file, in request order. A file that cannot be read is its error.
pub struct Answer<T> {
    pub facts: Vec<io::Result<T>>,
    pub counts: Counts,
}

pub struct FactStore {
    /// `None`: nothing is kept.
    folder: Option<PathBuf>,
}

/// Names the running build, so facts of another version or of a rebuilt engine are never used.
fn build_id() -> &'static str {
    static BUILD: OnceLock<String> = OnceLock::new();
    BUILD.get_or_init(|| {
        let stamp = std::env::current_exe().and_then(|exe| Stamp::of(&exe)).ok();
        format!("{} {stamp:?}", crate::VERSION)
    })
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

impl FactStore {
    pub fn new(folder: Option<PathBuf>) -> FactStore {
        FactStore { folder }
    }

    fn pack_path(&self, step: &str, root: &Path) -> Option<PathBuf> {
        let name = hex(format!("{}\n{step}\n{}", build_id(), root.display()).as_bytes());
        Some(self.folder.as_ref()?.join(format!("{}.{EXTENSION}", &name[..40])))
    }

    /// The facts of `step` for `files`, given relative to `root`: kept from an earlier call, or
    /// `build` run on the file's bytes.
    ///
    /// `build` must depend on the bytes and on nothing else. A step that also needs the path, the
    /// file's place in the load order or a setting returns facts without them, and the caller adds
    /// them.
    pub fn facts<T>(&self, step: &str, root: &Path, files: &[String], build: impl Fn(Vec<u8>) -> T + Sync) -> Answer<T>
    where
        T: Serialize + DeserializeOwned + Send + Sync,
    {
        let Some(pack) = self.pack_path(step, root) else {
            let facts: Vec<io::Result<T>> = files.par_iter().map(|file| fs::read(root.join(file)).map(&build)).collect();
            let built = facts.iter().filter(|facts| facts.is_ok()).count();
            return Answer { facts, counts: Counts { built, ..Counts::default() } };
        };
        let mut old: HashMap<String, Kept<T>> = read_pack(&pack).unwrap_or_default();
        let before: Vec<Option<Kept<T>>> = files.iter().map(|file| old.remove(file)).collect();
        let looked: Vec<Looked<T>> = files.par_iter().zip(before).map(|(file, kept)| look(&root.join(file), kept, &build)).collect();

        let mut counts = Counts::default();
        for one in &looked {
            match one {
                Looked::Kept(_) => counts.kept += 1,
                Looked::Confirmed(_) => counts.confirmed += 1,
                Looked::Built(_) | Looked::Unstable(_) => counts.built += 1,
                Looked::Failed(_) => {}
            }
        }
        // A confirmed file that is still racy changes nothing worth writing.
        let news = looked.iter().any(|one| match one {
            Looked::Built(_) => true,
            Looked::Confirmed(kept) => !kept.racy,
            _ => false,
        });
        if news {
            // Another caller of this step may ask for other folders, so what it kept stays while
            // its files exist.
            old.retain(|file, _| root.join(file).is_file());
            let mut entries: Vec<(&str, &Kept<T>)> = old.iter().map(|(file, kept)| (file.as_str(), kept)).collect();
            entries.extend(files.iter().zip(&looked).filter_map(|(file, one)| Some((file.as_str(), one.kept()?))));
            entries.sort_by_key(|(file, _)| *file);
            counts.written = write_pack(&pack, &entries).is_ok();
        }
        Answer { facts: looked.into_iter().map(Looked::into_facts).collect(), counts }
    }

    /// Removes packs and unfinished writes older than `age`. `serve` calls it once at start.
    pub fn clean(&self, age: Duration) {
        let Some(entries) = self.folder.as_ref().and_then(|folder| fs::read_dir(folder).ok()) else { return };
        for path in entries.flatten().map(|entry| entry.path()) {
            let ours = path.extension().is_some_and(|extension| extension == EXTENSION || extension == "part");
            let old = fs::metadata(&path).and_then(|meta| meta.modified()).is_ok_and(|time| time.elapsed().is_ok_and(|since| since >= age));
            if ours && old {
                let _ = fs::remove_file(path);
            }
        }
    }
}

enum Looked<T> {
    Kept(Kept<T>),
    Confirmed(Kept<T>),
    Built(Kept<T>),
    /// The file changed while it was read: this call answers from what it read, as a call without
    /// a store would, and nothing is kept.
    Unstable(T),
    Failed(io::Error),
}

impl<T> Looked<T> {
    fn kept(&self) -> Option<&Kept<T>> {
        match self {
            Looked::Kept(kept) | Looked::Confirmed(kept) | Looked::Built(kept) => Some(kept),
            Looked::Unstable(_) | Looked::Failed(_) => None,
        }
    }

    fn into_facts(self) -> io::Result<T> {
        match self {
            Looked::Kept(kept) | Looked::Confirmed(kept) | Looked::Built(kept) => Ok(kept.facts),
            Looked::Unstable(facts) => Ok(facts),
            Looked::Failed(error) => Err(error),
        }
    }
}

fn look<T>(path: &Path, kept: Option<Kept<T>>, build: &(impl Fn(Vec<u8>) -> T + Sync)) -> Looked<T> {
    let stamp = Stamp::of(path).ok();
    let kept = match kept {
        Some(kept) if !kept.racy && Some(kept.stamp) == stamp => return Looked::Kept(kept),
        kept => kept,
    };
    // Taken before the read: a write during the read then counts as racy or moves the stamp.
    let read_at = SystemTime::now();
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => return Looked::Failed(error),
    };
    let Some(stamp) = stamp.filter(|before| Stamp::of(path).is_ok_and(|after| after == *before)) else {
        return Looked::Unstable(build(bytes));
    };
    let content = hex(&bytes);
    let racy = stamp.racy_at(read_at);
    match kept {
        Some(kept) if kept.content == content => Looked::Confirmed(Kept { stamp, racy, ..kept }),
        _ => Looked::Built(Kept { stamp, racy, content, facts: build(bytes) }),
    }
}

/// A pack is the SHA-256 of its body in hex, a line feed and the body, so a file cut short or
/// changed on disk is noticed. `None` for any pack that cannot be used.
fn read_pack<T: DeserializeOwned>(path: &Path) -> Option<HashMap<String, Kept<T>>> {
    let bytes = fs::read(path).ok()?;
    let (sum, body) = bytes.split_at_checked(64)?;
    let body = body.strip_prefix(b"\n")?;
    if hex(body).as_bytes() != sum {
        return None;
    }
    let entries: Vec<(String, Kept<T>)> = serde_json::from_slice(body).ok()?;
    Some(entries.into_iter().collect())
}

/// Writes a new file and renames it over the pack, so a reader sees the old or the new pack. When
/// two engines write at once the later one wins, and what the other added is built again. On
/// Windows the rename can be refused while another program holds the pack; it then stays as it is.
fn write_pack<T: Serialize>(path: &Path, entries: &[(&str, &Kept<T>)]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let body = serde_json::to_vec(entries)?;
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let part = path.with_extension(format!("{}-{}.part", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let written = (|| {
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).open(&part)?;
        file.write_all(hex(&body).as_bytes())?;
        file.write_all(b"\n")?;
        file.write_all(&body)?;
        drop(file);
        fs::rename(&part, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    const OLD: Duration = Duration::from_secs(3600);

    struct Setup {
        folder: PathBuf,
        store: FactStore,
    }

    impl Setup {
        fn new(name: &str) -> Setup {
            let folder = std::env::temp_dir().join(format!("hoi4-fact-store-{}-{name}", std::process::id()));
            fs::create_dir_all(folder.join("mod")).unwrap();
            let store = FactStore::new(Some(folder.join("store")));
            Setup { folder, store }
        }

        fn root(&self) -> PathBuf {
            self.folder.join("mod")
        }

        /// Writes a source file whose modification time is `age` in the past.
        fn write(&self, name: &str, text: &str, age: Duration) {
            self.write_at(name, text, SystemTime::now() - age);
        }

        fn write_at(&self, name: &str, text: &str, time: SystemTime) {
            let path = self.root().join(name);
            fs::write(&path, text).unwrap();
            File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        }

        /// The text of each file, `-` for one that cannot be read, and the counts.
        fn ask(&self, names: &[&str]) -> (Vec<String>, Counts) {
            let files: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
            let answer = self.store.facts("text", &self.root(), &files, |bytes| String::from_utf8(bytes).unwrap());
            (answer.facts.into_iter().map(|facts| facts.unwrap_or_else(|_| "-".into())).collect(), answer.counts)
        }

        fn packs(&self) -> Vec<PathBuf> {
            fs::read_dir(self.folder.join("store")).unwrap().flatten().map(|entry| entry.path()).collect()
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    fn counts(kept: usize, confirmed: usize, built: usize, written: bool) -> Counts {
        Counts { kept, confirmed, built, written }
    }

    #[test]
    fn a_second_call_reads_no_file_and_writes_nothing() {
        let setup = Setup::new("second");
        setup.write("a.txt", "a = 1", OLD);
        setup.write("b.txt", "b = 1", OLD);
        assert_eq!(setup.ask(&["a.txt", "b.txt"]), (vec!["a = 1".into(), "b = 1".into()], counts(0, 0, 2, true)));
        assert_eq!(setup.ask(&["b.txt", "a.txt"]), (vec!["b = 1".into(), "a = 1".into()], counts(2, 0, 0, false)));
    }

    #[test]
    fn an_edit_of_equal_size_reads_that_file_only() {
        let setup = Setup::new("edit");
        setup.write("a.txt", "a = 1", OLD);
        setup.write("b.txt", "b = 1", OLD);
        setup.ask(&["a.txt", "b.txt"]);
        setup.write("a.txt", "a = 2", OLD / 2);
        assert_eq!(setup.ask(&["a.txt", "b.txt"]), (vec!["a = 2".into(), "b = 1".into()], counts(1, 0, 1, true)));
    }

    #[test]
    fn a_fresh_file_is_compared_by_content_even_when_its_time_stands_still() {
        let setup = Setup::new("racy");
        let now = SystemTime::now();
        setup.write_at("a.txt", "a = 1", now);
        setup.ask(&["a.txt"]);
        assert_eq!(setup.ask(&["a.txt"]), (vec!["a = 1".into()], counts(0, 1, 0, false)));
        setup.write_at("a.txt", "a = 2", now);
        assert_eq!(setup.ask(&["a.txt"]).0, ["a = 2"]);
    }

    #[test]
    fn a_touched_file_with_the_same_content_is_not_parsed_again() {
        let setup = Setup::new("touched");
        setup.write("a.txt", "a = 1", OLD);
        setup.ask(&["a.txt"]);
        setup.write("a.txt", "a = 1", OLD / 2);
        assert_eq!(setup.ask(&["a.txt"]).1, counts(0, 1, 0, true));
        assert_eq!(setup.ask(&["a.txt"]).1, counts(1, 0, 0, false));
    }

    #[test]
    fn a_deleted_file_is_an_error_and_a_file_of_another_question_stays() {
        let setup = Setup::new("deleted");
        setup.write("a.txt", "a = 1", OLD);
        setup.write("b.txt", "b = 1", OLD);
        setup.write("c.txt", "c = 1", OLD);
        setup.ask(&["a.txt", "b.txt"]);
        setup.ask(&["c.txt"]);
        fs::remove_file(setup.root().join("a.txt")).unwrap();
        assert_eq!(setup.ask(&["a.txt", "b.txt", "c.txt"]), (vec!["-".into(), "b = 1".into(), "c = 1".into()], counts(2, 0, 0, false)));
    }

    #[test]
    fn a_damaged_pack_is_built_again() {
        let setup = Setup::new("damaged");
        setup.write("a.txt", "a = 1", OLD);
        setup.ask(&["a.txt"]);
        let pack = setup.packs().remove(0);
        let good = fs::read(&pack).unwrap();
        let mut flipped = good.clone();
        *flipped.last_mut().unwrap() ^= 1;
        for bad in [&good[..good.len() / 2], &good[..10], &flipped[..], b""] {
            fs::write(&pack, bad).unwrap();
            assert_eq!(setup.ask(&["a.txt"]), (vec!["a = 1".into()], counts(0, 0, 1, true)));
        }
        assert_eq!(setup.ask(&["a.txt"]).1, counts(1, 0, 0, false));
    }

    #[test]
    fn two_steps_and_two_roots_do_not_mix() {
        let setup = Setup::new("steps");
        setup.write("a.txt", "a = 1", OLD);
        setup.ask(&["a.txt"]);
        let lengths = setup.store.facts("length", &setup.root(), &["a.txt".to_string()], |bytes| bytes.len());
        assert_eq!(lengths.facts[0].as_ref().unwrap(), &5);
        let other = setup.store.facts("text", &setup.folder, &["mod/a.txt".to_string()], |bytes| bytes.len());
        assert_eq!(other.counts, counts(0, 0, 1, true));
        assert_eq!(setup.packs().len(), 3);
    }

    #[test]
    fn a_store_that_cannot_be_written_still_answers() {
        let setup = Setup::new("refused");
        setup.write("a.txt", "a = 1", OLD);
        fs::write(setup.folder.join("store"), "a file where the folder should be").unwrap();
        assert_eq!(setup.ask(&["a.txt"]), (vec!["a = 1".into()], counts(0, 0, 1, false)));
    }

    #[test]
    fn engines_that_read_and_write_at_once_always_answer_correctly() {
        let setup = Setup::new("parallel");
        let names: Vec<String> = (0..20).map(|i| format!("{i}.txt")).collect();
        for name in &names {
            setup.write(name, name, OLD);
        }
        std::thread::scope(|scope| {
            for part in 0..8 {
                let (setup, names) = (&setup, &names);
                scope.spawn(move || {
                    for _ in 0..10 {
                        let asked: Vec<&str> = names.iter().skip(part).map(String::as_str).collect();
                        assert_eq!(setup.ask(&asked).0, asked);
                    }
                });
            }
        });
        assert_eq!(setup.packs().len(), 1, "no unfinished write is left");
    }

    #[test]
    fn cleaning_removes_old_packs_only() {
        let setup = Setup::new("clean");
        setup.write("a.txt", "a = 1", OLD);
        setup.ask(&["a.txt"]);
        setup.store.clean(OLD);
        assert_eq!(setup.packs().len(), 1);
        setup.store.clean(Duration::ZERO);
        assert_eq!(setup.packs().len(), 0);
    }
}
