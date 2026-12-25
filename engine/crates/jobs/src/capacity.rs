//! Execution capacity shared by every server process that uses one private state folder.
//!
//! Adapted from `src/hoi4_agent_tools/core/shared-request-capacity.ts`, commit `b55a8aad`. The
//! slots are the same folders (`request-capacity/<host hash>/<slot>/<pid>-<uuid>.lease`), so a
//! Rust process and a TypeScript process share one pool and reap each other's dead leases.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hoi4_core::canonical::sha256_hex;
use hoi4_os::{ProcessState, process_state};
use hoi4_txn::paths::{canonical_path, contained_generated_path};

use crate::clock::{CancelToken, Clock};
use crate::error::{JobError, JobResult};
use crate::fsutil::{DEFAULT_SHARING_ATTEMPTS, create_new_private, is_sharing_violation, random_unit, retry_windows_sharing, secure_id, sharing_retry_delay};

/// A leftover empty slot younger than this may belong to a holder that has not written its lease.
const EMPTY_SLOT_GRACE_MS: i64 = 30_000;

type MakeDirectory = dyn Fn(&Path) -> io::Result<()> + Send + Sync;

/// Options of one capacity pool.
#[derive(Clone)]
pub struct CapacityOptions {
    /// How long one slot may stay delete-pending on Windows before admission fails.
    pub delete_pending_limit_ms: i64,
    /// Treat a lease older than this as abandoned even when a process with its pid is alive.
    /// Only for locks whose holders finish quickly.
    pub lease_max_age_ms: Option<i64>,
    pub clock: Arc<dyn Clock>,
    /// Whether Windows sharing rules apply; tests turn it on elsewhere.
    pub windows: bool,
}

impl Default for CapacityOptions {
    fn default() -> Self {
        Self { delete_pending_limit_ms: 60_000, lease_max_age_ms: None, clock: Arc::new(crate::clock::SystemClock), windows: cfg!(windows) }
    }
}

/// Bounds heavy work across processes that share the same private server state.
pub struct SharedRequestCapacity {
    state_root: Option<PathBuf>,
    capacity: usize,
    options: CapacityOptions,
    make_directory: Arc<MakeDirectory>,
}

/// The lease a running action holds: its slot, and the handoff of that slot to a child process.
pub struct CapacityLease {
    slot: PathBuf,
    owner: PathBuf,
    transferred_pid: Option<u32>,
    available: bool,
    options: CapacityOptions,
    cancel: CancelToken,
}

impl CapacityLease {
    /// Moves the slot to another live process before it admits work in a newly started child.
    pub fn handoff_to_process(&mut self, pid: u32) -> JobResult<()> {
        if !self.available {
            return Err(JobError::new("REQUEST_LEASE_STORAGE_REQUIRED", "Worker ownership transfer requires persistent capacity storage"));
        }
        if self.transferred_pid.is_some() {
            return Err(JobError::new("REQUEST_LEASE_ALREADY_TRANSFERRED", "The capacity lease already belongs to a child process"));
        }
        if pid == 0 || pid == std::process::id() || process_state(pid) == ProcessState::Dead {
            return Err(JobError::new("REQUEST_LEASE_OWNER_INVALID", "Capacity can only transfer to another live process"));
        }
        let next = self.slot.join(format!("{pid}-{}.lease", uuid_tail()));
        let renamed =
            retry_windows_sharing(self.options.clock.as_ref(), &self.cancel, self.options.windows, DEFAULT_SHARING_ATTEMPTS, || fs::rename(&self.owner, &next));
        match renamed {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(JobError::new("REQUEST_LEASE_HANDOFF_LOST", "The capacity lease disappeared before worker dispatch"));
            }
            Err(error) => return Err(JobError::io("the capacity lease cannot be transferred", &error)),
        }
        self.owner = next;
        self.transferred_pid = Some(pid);
        Ok(())
    }

    /// Takes a transferred slot back once its worker finished and went idle.
    pub fn reclaim_from_process(&mut self) -> JobResult<()> {
        if self.transferred_pid.is_none() {
            return Ok(());
        }
        let next = self.slot.join(format!("{}-{}.lease", std::process::id(), uuid_tail()));
        retry_windows_sharing(self.options.clock.as_ref(), &self.cancel, self.options.windows, DEFAULT_SHARING_ATTEMPTS, || fs::rename(&self.owner, &next))
            .map_err(|error| JobError::io("the capacity lease cannot be reclaimed", &error))?;
        self.owner = next;
        self.transferred_pid = None;
        Ok(())
    }

    /// Whether the slot is held by a child process that still runs.
    pub fn transferred_pid(&self) -> Option<u32> {
        self.transferred_pid
    }
}

fn uuid_tail() -> String {
    secure_id("x")[2..].to_owned()
}

/// `^([1-9][0-9]*)-[0-9a-f-]{36}\.lease$`: the pid of a lease file name.
fn lease_pid(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(".lease")?;
    let (pid, uuid) = stem.split_once('-')?;
    if pid.is_empty() || pid.starts_with('0') || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // The uuid part keeps its own dashes: 36 characters of hex and dashes.
    if uuid.len() != 36 || !uuid.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-') {
        return None;
    }
    pid.parse().ok()
}

fn process_alive(pid: u64) -> bool {
    u32::try_from(pid).ok().is_none_or(|pid| process_state(pid) != ProcessState::Dead)
}

impl SharedRequestCapacity {
    pub fn new(state_root: Option<PathBuf>, capacity: usize, options: CapacityOptions) -> Self {
        Self { state_root, capacity, options, make_directory: Arc::new(|path| fs::create_dir(path)) }
    }

    /// Replaces the directory creation, so a test can make a slot look delete-pending.
    pub fn with_make_directory(mut self, make_directory: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static) -> Self {
        self.make_directory = Arc::new(make_directory);
        self
    }

    fn pool_root(&self, state_root: &Path) -> JobResult<PathBuf> {
        let state = canonical_path(state_root)?;
        let host = hoi4_os::hostname().unwrap_or_default().to_lowercase();
        let host_hash = sha256_hex(host.as_bytes());
        let root = contained_generated_path(&state, &["request-capacity", &host_hash[..16]])?;
        fs::create_dir_all(&root).map_err(|error| JobError::io("capacity storage cannot be created", &error))?;
        Ok(root)
    }

    /// Runs `action` while holding one slot. The slot is freed when the action returns, unless a
    /// child process that still runs holds it.
    pub fn run<T>(&self, cancel: &CancelToken, action: impl FnOnce(&mut CapacityLease) -> JobResult<T>) -> JobResult<T> {
        self.run_until(cancel, None, action)
    }

    /// Like [`Self::run`], but gives up waiting for a slot at `deadline_ms` (clock time) with
    /// `REQUEST_WAIT_TIMEOUT`. The bound never interrupts an action that already runs.
    pub fn run_until<T>(&self, cancel: &CancelToken, deadline_ms: Option<i64>, action: impl FnOnce(&mut CapacityLease) -> JobResult<T>) -> JobResult<T> {
        cancel.check()?;
        let Some(state_root) = &self.state_root else {
            let mut lease = CapacityLease {
                slot: PathBuf::new(),
                owner: PathBuf::new(),
                transferred_pid: None,
                available: false,
                options: self.options.clone(),
                cancel: cancel.clone(),
            };
            return action(&mut lease);
        };
        let root = self.pool_root(state_root)?;
        let lease_name = format!("{}-{}.lease", std::process::id(), uuid_tail());
        let mut pending_since: Vec<Option<i64>> = vec![None; self.capacity];
        let mut waits = 0_u32;
        let clock = self.options.clock.clone();
        loop {
            cancel.check()?;
            for index in 0..self.capacity {
                let slot = root.join(index.to_string());
                match (self.make_directory)(&slot) {
                    Ok(()) => pending_since[index] = None,
                    Err(error) => {
                        // Windows can keep a delete-pending directory after rmdir returns, and
                        // then reports a sharing error rather than "exists". The bound is elapsed
                        // time. No work is admitted until a later mkdir succeeds.
                        if is_sharing_violation(&error, self.options.windows) {
                            let since = *pending_since[index].get_or_insert_with(|| clock.now_ms());
                            if clock.now_ms() - since >= self.options.delete_pending_limit_ms {
                                let code = if error.kind() == io::ErrorKind::PermissionDenied { "EPERM" } else { "EBUSY" };
                                return Err(JobError::new(
                                    "REQUEST_CAPACITY_UNAVAILABLE",
                                    format!("An execution capacity slot stayed unavailable ({code}) beyond its admission window"),
                                ));
                            }
                            self.reap(&slot)?;
                            continue;
                        }
                        if error.kind() != io::ErrorKind::AlreadyExists {
                            return Err(JobError::io("an execution capacity slot cannot be created", &error));
                        }
                        pending_since[index] = None;
                        self.reap(&slot)?;
                        continue;
                    }
                }
                let owner = slot.join(&lease_name);
                let written =
                    retry_windows_sharing(clock.as_ref(), cancel, self.options.windows, DEFAULT_SHARING_ATTEMPTS, || create_new_private(&owner, b"").map(drop));
                if let Err(error) = written {
                    // A competing stale-owner cleanup can remove an empty slot before our owner
                    // file is published. No work starts until the owner exists.
                    if error.kind() == io::ErrorKind::NotFound {
                        continue;
                    }
                    let _ = fs::remove_dir(&slot);
                    return Err(JobError::io("the capacity lease cannot be written", &error));
                }
                let mut lease =
                    CapacityLease { slot: slot.clone(), owner, transferred_pid: None, available: true, options: self.options.clone(), cancel: cancel.clone() };
                let outcome = match cancel.check() {
                    Ok(()) => action(&mut lease),
                    Err(error) => Err(error),
                };
                self.release(&lease);
                return outcome;
            }
            // Short first waits keep a briefly held lock responsive; the cap and jitter keep many
            // contending processes from polling the shared directory in lockstep.
            waits += 1;
            if deadline_ms.is_some_and(|deadline| clock.now_ms() >= deadline) {
                return Err(JobError::new("REQUEST_WAIT_TIMEOUT", "Waiting for execution capacity took too long"));
            }
            let wait = (sharing_retry_delay(waits) as f64 * (0.75 + random_unit() / 2.0)) as u64;
            if clock.sleep(wait.max(1), cancel) {
                cancel.check()?;
            }
        }
    }

    fn release(&self, lease: &CapacityLease) {
        // A launcher can fail while its admitted child still runs. Keep that child's lease until
        // process-exit evidence permits a later reaper to reclaim it.
        if lease.transferred_pid.is_some_and(|pid| process_state(pid) != ProcessState::Dead) {
            return;
        }
        let _ =
            retry_windows_sharing(self.options.clock.as_ref(), &lease.cancel, self.options.windows, DEFAULT_SHARING_ATTEMPTS, || fs::remove_file(&lease.owner));
        let _ = fs::remove_dir(&lease.slot);
    }

    fn lease_expired(&self, lease: &Path) -> bool {
        let Some(max_age) = self.options.lease_max_age_ms else { return false };
        let Ok(modified) = fs::symlink_metadata(lease).and_then(|metadata| metadata.modified()) else { return false };
        let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH) else { return false };
        self.options.clock.now_ms() - since_epoch.as_millis() as i64 > max_age
    }

    fn reap(&self, slot: &Path) -> JobResult<()> {
        let metadata = match fs::symlink_metadata(slot) {
            Ok(metadata) => metadata,
            Err(_) => return Ok(()),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(JobError::new("PATH_GENERATED_ROOT_ESCAPE", "Execution capacity slot must be a real directory beneath its private root"));
        }
        let owners: Vec<String> = match fs::read_dir(slot) {
            Ok(entries) => entries.filter_map(|entry| entry.ok()).map(|entry| entry.file_name().to_string_lossy().into_owned()).collect(),
            Err(_) => return Ok(()),
        };
        if owners.is_empty() {
            let modified =
                metadata.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |elapsed| elapsed.as_millis() as i64);
            if self.options.clock.now_ms() - modified < EMPTY_SLOT_GRACE_MS {
                return Ok(());
            }
        } else {
            for name in &owners {
                let Some(pid) = lease_pid(name) else { return Ok(()) };
                if process_alive(pid) && !self.lease_expired(&slot.join(name)) {
                    return Ok(());
                }
                // Unique owner names prevent a concurrent reaper from deleting a new lease.
                let _ = fs::remove_file(slot.join(name));
            }
        }
        let _ = fs::remove_dir(slot);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn state() -> tempfile::TempDir {
        tempfile::tempdir().expect("scratch folder")
    }

    fn slots(root: &Path) -> Vec<String> {
        let mut names = Vec::new();
        let base = root.join("request-capacity");
        if let Ok(hosts) = fs::read_dir(&base) {
            for host in hosts.flatten() {
                for slot in fs::read_dir(host.path()).into_iter().flatten().flatten() {
                    names.push(slot.file_name().to_string_lossy().into_owned());
                }
            }
        }
        names
    }

    fn host_pool(root: &Path) -> PathBuf {
        let host = sha256_hex(hoi4_os::hostname().unwrap_or_default().to_lowercase().as_bytes());
        canonical_path(root).unwrap().join("request-capacity").join(&host[..16])
    }

    #[test]
    fn runs_without_storage_but_refuses_a_handoff() {
        let capacity = SharedRequestCapacity::new(None, 2, CapacityOptions::default());
        let error = capacity.run(&CancelToken::new(), |lease| lease.handoff_to_process(1).map(|()| 0)).unwrap_err();
        assert_eq!(error.code, "REQUEST_LEASE_STORAGE_REQUIRED");
    }

    #[test]
    fn never_exceeds_its_capacity_and_frees_each_slot() {
        let dir = state();
        let capacity = Arc::new(SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 2, CapacityOptions::default()));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..8 {
            let (capacity, active, peak) = (capacity.clone(), active.clone(), peak.clone());
            threads.push(std::thread::spawn(move || {
                capacity
                    .run(&CancelToken::new(), |_lease| {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap();
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(peak.load(Ordering::SeqCst) <= 2);
        assert!(slots(dir.path()).is_empty());
    }

    #[test]
    fn releases_the_lease_when_the_action_fails() {
        let dir = state();
        let capacity = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, CapacityOptions::default());
        let error = capacity.run::<()>(&CancelToken::new(), |_| Err(JobError::new("BOOM", "no"))).unwrap_err();
        assert_eq!(error.code, "BOOM");
        assert!(slots(dir.path()).is_empty());
    }

    #[test]
    fn a_cancelled_wait_leaves_the_owner_undisturbed() {
        let dir = state();
        let capacity = Arc::new(SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, CapacityOptions::default()));
        let (entered, entered_receiver) = std::sync::mpsc::channel();
        let (finish, finish_receiver) = std::sync::mpsc::channel::<()>();
        let holder = {
            let capacity = capacity.clone();
            std::thread::spawn(move || {
                capacity
                    .run(&CancelToken::new(), |_| {
                        entered.send(()).unwrap();
                        finish_receiver.recv().unwrap();
                        Ok(())
                    })
                    .unwrap();
            })
        };
        entered_receiver.recv().unwrap();
        let token = CancelToken::new();
        let waiter = {
            let (capacity, token) = (capacity.clone(), token.clone());
            std::thread::spawn(move || capacity.run(&token, |_| Ok(())).unwrap_err())
        };
        std::thread::sleep(std::time::Duration::from_millis(60));
        token.cancel();
        assert!(waiter.join().unwrap().is_abort());
        assert_eq!(slots(dir.path()), vec!["0".to_owned()]);
        finish.send(()).unwrap();
        holder.join().unwrap();
        assert!(slots(dir.path()).is_empty());
    }

    #[test]
    fn recovers_a_dead_process_lease_and_never_deletes_a_live_owner() {
        let dir = state();
        let capacity = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, CapacityOptions::default());
        // A dead owner: a pid no live process has.
        let pool = host_pool(dir.path());
        fs::create_dir_all(pool.join("0")).unwrap();
        let dead = pool.join("0").join(format!("{}-{}.lease", 4_194_301, uuid_tail()));
        fs::write(&dead, b"").unwrap();
        capacity.run(&CancelToken::new(), |_| Ok(())).unwrap();
        assert!(!dead.exists());
        // A live owner (this process, another lease name) keeps its slot: the waiter is cancelled.
        let live = pool.join("0").join(format!("{}-{}.lease", std::process::id(), uuid_tail()));
        fs::create_dir_all(pool.join("0")).unwrap();
        fs::write(&live, b"").unwrap();
        let token = CancelToken::new();
        let clock = FakeClock::new(1_000, 50);
        let options = CapacityOptions { clock: clock.clone(), ..CapacityOptions::default() };
        let waiting = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, options);
        let canceller = {
            let token = token.clone();
            let clock = clock.clone();
            std::thread::spawn(move || {
                while clock.sleeps() < 5 {
                    std::thread::yield_now();
                }
                token.cancel();
            })
        };
        let error = waiting.run(&token, |_| Ok(())).unwrap_err();
        canceller.join().unwrap();
        assert!(error.is_abort());
        assert!(live.exists());
    }

    #[test]
    fn reclaims_an_expired_lease_of_a_live_pid_only_when_asked_to() {
        let dir = state();
        let pool = host_pool(dir.path());
        fs::create_dir_all(pool.join("0")).unwrap();
        let old = pool.join("0").join(format!("{}-{}.lease", std::process::id(), uuid_tail()));
        let file = fs::File::create(&old).unwrap();
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3_600);
        file.set_modified(hour_ago).unwrap();
        drop(file);
        let options = CapacityOptions { lease_max_age_ms: Some(600_000), ..CapacityOptions::default() };
        let capacity = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, options);
        capacity.run(&CancelToken::new(), |_| Ok(())).unwrap();
        assert!(!old.exists());
    }

    #[test]
    fn a_lease_lost_before_handoff_is_a_distinct_failure() {
        let dir = state();
        let capacity = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, CapacityOptions::default());
        let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sleep" })
            .args(if cfg!(windows) { vec!["/C", "ping -n 6 127.0.0.1 >NUL"] } else { vec!["5"] })
            .spawn()
            .unwrap();
        let error = capacity
            .run(&CancelToken::new(), |lease| {
                fs::remove_file(&lease.owner).unwrap();
                lease.handoff_to_process(child.id())
            })
            .unwrap_err();
        assert_eq!(error.code, "REQUEST_LEASE_HANDOFF_LOST");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn keeps_a_transferred_lease_until_the_child_exits() {
        let dir = state();
        let capacity = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, CapacityOptions::default());
        let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sleep" })
            .args(if cfg!(windows) { vec!["/C", "ping -n 6 127.0.0.1 >NUL"] } else { vec!["5"] })
            .spawn()
            .unwrap();
        let pid = child.id();
        let error = capacity
            .run::<()>(&CancelToken::new(), |lease| {
                lease.handoff_to_process(pid)?;
                Err(JobError::new("LAUNCH_FAILED", "launcher failed"))
            })
            .unwrap_err();
        assert_eq!(error.code, "LAUNCH_FAILED");
        // The child still runs, so its slot stays held under its own pid.
        let held =
            fs::read_dir(host_pool(dir.path()).join("0")).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(held.len(), 1);
        assert!(held[0].starts_with(&format!("{pid}-")));
        let _ = child.kill();
        let _ = child.wait();
        // Once it is dead the next admission reaps it.
        capacity.run(&CancelToken::new(), |_| Ok(())).unwrap();
        assert!(slots(dir.path()).is_empty());
    }

    #[test]
    fn a_persistently_delete_pending_slot_is_bounded_by_elapsed_time() {
        let dir = state();
        let clock = FakeClock::new(1_000, 10_000);
        let options = CapacityOptions { clock: clock.clone(), windows: true, delete_pending_limit_ms: 60_000, ..CapacityOptions::default() };
        let capacity = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, options)
            .with_make_directory(|_| Err(io::Error::from(io::ErrorKind::PermissionDenied)));
        let ran = AtomicUsize::new(0);
        let error = capacity
            .run(&CancelToken::new(), |_| {
                ran.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code, "REQUEST_CAPACITY_UNAVAILABLE");
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn retries_temporary_make_directory_failures_without_running_twice() {
        let dir = state();
        let failures = Arc::new(AtomicUsize::new(0));
        let seen = failures.clone();
        let options = CapacityOptions { clock: FakeClock::new(1_000, 1_000), windows: true, ..CapacityOptions::default() };
        let capacity = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, options).with_make_directory(move |path| {
            if seen.fetch_add(1, Ordering::SeqCst) < 2 { Err(io::Error::from(io::ErrorKind::PermissionDenied)) } else { fs::create_dir(path) }
        });
        let ran = AtomicUsize::new(0);
        capacity.run(&CancelToken::new(), |_| Ok(ran.fetch_add(1, Ordering::SeqCst))).unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn refuses_a_linked_slot_without_touching_its_target() {
        let dir = state();
        let outside = state();
        let pool = host_pool(dir.path());
        fs::create_dir_all(&pool).unwrap();
        let victim = outside.path().join("0.lease");
        fs::write(&victim, b"keep").unwrap();
        let link = pool.join("0");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(outside.path(), &link);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(outside.path(), &link);
        if made.is_err() {
            return; // Symbolic links need a privilege on this machine; not run here.
        }
        let capacity = SharedRequestCapacity::new(Some(dir.path().to_path_buf()), 1, CapacityOptions::default());
        let error = capacity.run(&CancelToken::new(), |_| Ok(())).unwrap_err();
        assert_eq!(error.code, "PATH_GENERATED_ROOT_ESCAPE");
        assert!(victim.exists());
    }
}
