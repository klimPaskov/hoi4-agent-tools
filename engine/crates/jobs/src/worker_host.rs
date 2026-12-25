//! Supervision of isolated job workers.
//!
//! Adapted from `src/hoi4_agent_tools/core/job-worker-host.ts` and `job-worker.ts`, commit
//! `b55a8aad`. Workers are processes the host starts through a [`WorkerLauncher`]; the process
//! boundary is behind [`WorkerProcess`] so the supervision rules (admission, handoff of the
//! capacity slot, the 30 s acceptance window, deadline and cancellation enforcement, bounded
//! recovery, warm reuse with workspace affinity) are tested with scripted workers on a fake clock.
//!
//! The wire protocol of [`ChildWorker`] and [`worker_main`] is one JSON object per line:
//! host to worker `{"type":"job","workspaceId","jobId","principal"?}`, worker to host
//! `{"type":"ready"|"accepted"|"idle"}`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::capacity::{CapacityLease, SharedRequestCapacity};
use crate::clock::{CancelToken, Clock};
use crate::domain::is_domain_tool;
use crate::error::{JobError, JobResult};
use crate::public_text::job_failure_from_error;
use crate::record::{JobFailure, JobRecord, JobStatus, read_checkpoint_identity};
use crate::scheduler::RequestScheduler;
use crate::service::JobService;
use crate::store::{OwnerLiveness, job_owner_liveness};
use crate::worker_exit::{WorkerExitEvidence, classify_worker_exit, worker_error_marker};

const MAXIMUM_CHECKPOINT_RECOVERIES: usize = 2;
const MAXIMUM_PRE_DISPATCH_RECOVERIES: u64 = 2;
const WORKER_EXIT_MESSAGE: &str =
    "The worker stopped without publishing a terminal job outcome; its exit status is not available to this server, so retry the call";
/// Longest wait for the worker that holds a workspace's newest index while it finishes a
/// rewrite's after-edit check (decision D-98).
pub const WORKSPACE_WORKER_WAIT_MS: u64 = 15_000;
const ACCEPT_TIMEOUT_MS: u64 = 30_000;
const IDLE_REPORT_WAIT_MS: u64 = 10_000;
const STDERR_TAIL_BYTES: u64 = 16_384;
const RETAINED_STDERR_LOGS: usize = 10;

/// The job a worker is asked to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerJob {
    pub workspace_id: String,
    pub job_id: String,
    pub principal: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerEvent {
    Ready,
    Accepted,
    Idle,
    /// The process ended or its channel closed.
    Exited,
    /// Nothing happened within the wait.
    Timeout,
}

/// One started worker.
pub trait WorkerProcess: Send {
    fn pid(&self) -> u32;
    /// Alive, with its channel open.
    fn usable(&mut self) -> bool;
    fn send_job(&mut self, job: &WorkerJob) -> JobResult<()>;
    fn next_event(&mut self, timeout_ms: u64) -> WorkerEvent;
    /// The exit status once the process ended.
    fn exit_evidence(&mut self) -> Option<WorkerExitEvidence>;
    /// Stops the process and waits, bounded, for the operating system to report its exit.
    fn kill(&mut self);
    /// Closes the channel; the worker finishes its job and exits.
    fn disconnect(&mut self);
}

/// Starts workers that have completed their readiness handshake.
pub trait WorkerLauncher: Send + Sync {
    fn start(&self, heap_limit_mib: Option<u64>) -> JobResult<Box<dyn WorkerProcess>>;
}

/// Path-free failure of a coordination step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerStage {
    Admission,
    Startup,
    Handoff,
    Dispatch,
    Supervision,
}

impl WorkerStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Admission => "admission",
            Self::Startup => "startup",
            Self::Handoff => "handoff",
            Self::Dispatch => "dispatch",
            Self::Supervision => "supervision",
        }
    }
}

const NATIVE_FAILURE_CODES: [&str; 21] = [
    "EACCES",
    "EAGAIN",
    "EBADF",
    "EBUSY",
    "ECHILD",
    "ECONNRESET",
    "EEXIST",
    "EIO",
    "EMFILE",
    "ENFILE",
    "ENOENT",
    "ENOMEM",
    "ENOSPC",
    "ENOTDIR",
    "ENOTEMPTY",
    "EPERM",
    "EPIPE",
    "ESRCH",
    "ETIMEDOUT",
    "ERR_IPC_CHANNEL_CLOSED",
    "ERR_IPC_DISCONNECTED",
];

/// Maps a coordination failure to a stable, path-free job failure. `native` is a code of the
/// operating system (`ENOENT`), when the failure had one.
pub fn worker_failure(error: &JobError, native: Option<&str>, stage: WorkerStage) -> JobFailure {
    if !error.is_abort() && error.code != "JOB_IO_FAILED" {
        return job_failure_from_error(error);
    }
    match native.filter(|code| NATIVE_FAILURE_CODES.contains(code)) {
        None => JobFailure::new("JOB_WORKER_FAILED", format!("The isolated worker stopped without publishing a result (stage {})", stage.as_str())),
        Some(code) => JobFailure::new(
            &format!("JOB_WORKER_{code}"),
            format!("Worker coordination could not complete ({code}, stage {}); inspect the retained job outcome", stage.as_str()),
        ),
    }
}

/// Settings of the host.
#[derive(Debug, Clone)]
pub struct WorkerHostConfig {
    pub deadline_seconds: u64,
    pub cancel_grace_seconds: u64,
    /// Zero turns warm reuse off.
    pub idle_seconds: u64,
    pub max_heap_mib: Option<u64>,
    pub workspace_wait_ms: u64,
}

impl Default for WorkerHostConfig {
    fn default() -> Self {
        Self { deadline_seconds: 600, cancel_grace_seconds: 10, idle_seconds: 60, max_heap_mib: None, workspace_wait_ms: WORKSPACE_WORKER_WAIT_MS }
    }
}

struct IdleWorker {
    process: Box<dyn WorkerProcess>,
}

#[derive(Default)]
struct HostState {
    idle: Vec<IdleWorker>,
    /// The worker that ran each workspace's last job, and whether that job was a rewrite.
    workspace_workers: BTreeMap<String, (u32, bool)>,
    /// Every warm worker that ran a job on each workspace and so holds a scan of it.
    scanned: BTreeMap<String, BTreeSet<u32>>,
}

/// Bounded, fixed-entry worker execution. A client disconnecting never kills a worker; an
/// overdue or unresponsive cancelled read-only worker is stopped by its supervising host.
pub struct JobWorkerHost {
    jobs: Arc<JobService>,
    capacity: Arc<SharedRequestCapacity>,
    scheduler: RequestScheduler,
    launcher: Arc<dyn WorkerLauncher>,
    config: WorkerHostConfig,
    clock: Arc<dyn Clock>,
    owner: u64,
    state: Mutex<HostState>,
}

impl JobWorkerHost {
    pub fn new(
        jobs: Arc<JobService>,
        capacity: Arc<SharedRequestCapacity>,
        scheduler: RequestScheduler,
        launcher: Arc<dyn WorkerLauncher>,
        config: WorkerHostConfig,
    ) -> Self {
        let clock = jobs.store().clock().clone();
        Self { jobs, capacity, scheduler, launcher, config, clock, owner: std::process::id() as u64, state: Mutex::new(HostState::default()) }
    }

    /// Runs the job in a worker and returns its final record.
    pub fn run(&self, workspace_id: &str, id: &str, principal: Option<&str>) -> JobResult<JobRecord> {
        let initial = self.jobs.get(workspace_id, id, principal, None)?;
        if initial.status.is_terminal() {
            return Ok(initial);
        }
        if !is_domain_tool(&initial.request.tool_name) {
            return Err(JobError::new("JOB_OPERATION_UNAVAILABLE", "This domain has not yet been registered for worker execution"));
        }
        let cancel = CancelToken::new();
        if self.config.idle_seconds > 0 {
            self.await_workspace_worker(workspace_id, self.config.workspace_wait_ms);
        }
        let mut recovered: BTreeSet<String> = BTreeSet::new();
        let mut pre_dispatch_recoveries = 0;
        loop {
            let mut stage = WorkerStage::Admission;
            let attempt: JobResult<JobRecord> = (|| {
                self.scheduler
                    .run(self.owner, 1024, &cancel, || self.capacity.run(&cancel, |lease| self.launch(workspace_id, id, lease, &mut stage, principal)))?;
                stage = WorkerStage::Supervision;
                let current = self.jobs.get(workspace_id, id, principal, None)?;
                if current.status.is_terminal() {
                    return Ok(current);
                }
                if current.owner.as_ref().is_some_and(|owner| job_owner_liveness(owner) == OwnerLiveness::Alive) {
                    return self.follow_owner(workspace_id, id, principal);
                }
                Err(JobError::new("JOB_WORKER_EXIT", WORKER_EXIT_MESSAGE))
            })();
            let error = match attempt {
                Ok(record) => return Ok(record),
                Err(error) => error,
            };
            let current = self.jobs.get(workspace_id, id, principal, None)?;
            let owner_dead = current.owner.as_ref().is_some_and(|owner| job_owner_liveness(owner) == OwnerLiveness::Dead);
            if error.code == "REQUEST_LEASE_HANDOFF_LOST"
                && (current.status == JobStatus::Queued || owner_dead)
                && pre_dispatch_recoveries < MAXIMUM_PRE_DISPATCH_RECOVERIES
            {
                // No job request was sent to the child: another bounded admission attempt
                // cannot replay a read or a rewrite.
                pre_dispatch_recoveries += 1;
                self.clock.sleep(pre_dispatch_recoveries * 100, &cancel);
                continue;
            }
            if let Some(checkpoint) = read_checkpoint_identity(&current)
                && owner_dead
                && recovered.len() < MAXIMUM_CHECKPOINT_RECOVERIES
                && !recovered.contains(&checkpoint)
            {
                // A replacement revalidates source identity and checkpoint bytes in the normal
                // executor. Never replay writes, repeat a stalled frontier, or reclaim a live owner.
                recovered.insert(checkpoint);
                continue;
            }
            return self.jobs.fail_interrupted(workspace_id, id, &worker_failure(&error, None, stage), principal, &cancel);
        }
    }

    fn follow_owner(&self, workspace_id: &str, id: &str, principal: Option<&str>) -> JobResult<JobRecord> {
        let cancel = CancelToken::new();
        loop {
            let record = self.jobs.get(workspace_id, id, principal, None)?;
            if record.status.is_terminal() {
                return Ok(record);
            }
            let liveness = record.owner.as_ref().map_or(OwnerLiveness::Dead, job_owner_liveness);
            if liveness != OwnerLiveness::Alive {
                return Err(if liveness == OwnerLiveness::Unknown {
                    JobError::new("JOB_OWNER_UNRESOLVED", "The replacement execution owner cannot be verified on this host")
                } else {
                    JobError::new(
                        "JOB_WORKER_EXIT",
                        "The replacement worker stopped without publishing a terminal job outcome; its exit status belongs to the server that started it, so retry the call",
                    )
                });
            }
            self.clock.sleep(100, &cancel);
        }
    }

    fn launch(&self, workspace_id: &str, id: &str, lease: &mut CapacityLease, stage: &mut WorkerStage, principal: Option<&str>) -> JobResult<()> {
        // A job that finished, or that a live worker already runs, needs no new worker: another
        // launcher may have run it while this one waited for capacity.
        let current = self.jobs.get(workspace_id, id, principal, None)?;
        if current.status.is_terminal() {
            return Ok(());
        }
        if current.owner.as_ref().is_some_and(|owner| job_owner_liveness(owner) == OwnerLiveness::Alive) {
            return Ok(());
        }
        let warm = self.config.idle_seconds > 0;
        *stage = WorkerStage::Startup;
        let reused = if warm { self.take_idle_worker(Some(workspace_id)) } else { None };
        let was_reused = reused.is_some();
        let mut child = match reused {
            Some(child) => child,
            None => self.launcher.start(self.config.max_heap_mib)?,
        };
        *stage = WorkerStage::Handoff;
        if let Err(error) = lease.handoff_to_process(child.pid()) {
            // A reused worker that just exited cannot take the slot; no job reached it.
            if was_reused {
                return Err(JobError::new("REQUEST_LEASE_HANDOFF_LOST", "The warm worker stopped before it received the job"));
            }
            child.kill();
            return Err(error);
        }
        *stage = WorkerStage::Dispatch;
        let job = WorkerJob { workspace_id: workspace_id.to_owned(), job_id: id.to_owned(), principal: principal.map(str::to_owned) };
        if let Err(error) = self.dispatch(child.as_mut(), &job, was_reused) {
            child.disconnect();
            return Err(error);
        }
        // After this job the worker holds the workspace's newest scan and index.
        if warm {
            let mut state = self.state.lock().expect("host state lock");
            state.workspace_workers.insert(workspace_id.to_owned(), (child.pid(), current.request.mutation));
            state.scanned.entry(workspace_id.to_owned()).or_default().insert(child.pid());
        }
        // Without warm reuse the persistent job, not the launcher's lifetime, owns execution
        // once the child confirmed receipt, so close the channel.
        if !warm {
            child.disconnect();
        }
        *stage = WorkerStage::Supervision;
        let supervised_since = self.clock.now_ms();
        let mut cancellation_seen_at: Option<i64> = None;
        let none = CancelToken::new();
        loop {
            let record = self.jobs.get(workspace_id, id, principal, None)?;
            if record.status.is_terminal() {
                if warm {
                    self.keep_warm(child, lease, workspace_id);
                }
                return Ok(());
            }
            if let Some(owner) = &record.owner
                && owner.pid != u64::from(child.pid())
                && job_owner_liveness(owner) == OwnerLiveness::Alive
            {
                return Ok(());
            }
            // A worker blocked in synchronous analysis never reaches its own cancellation check,
            // so this process enforces the deadline and cancellation through the child handle.
            // Rewrites are never stopped here: their transaction journal owns write recovery.
            if !record.request.mutation {
                if record.cancel_requested && cancellation_seen_at.is_none() {
                    cancellation_seen_at = Some(self.clock.now_ms());
                }
                let overdue = self.clock.now_ms() - supervised_since > (self.config.deadline_seconds * 1000) as i64;
                let unresponsive = cancellation_seen_at.is_some_and(|seen| self.clock.now_ms() - seen > (self.config.cancel_grace_seconds * 1000) as i64);
                if overdue || unresponsive {
                    child.kill();
                    let during = record
                        .progress
                        .as_ref()
                        .map_or(String::new(), |progress| format!(" during: {}", progress.message.chars().take(160).collect::<String>()));
                    let failure = JobFailure::new(
                        "JOB_DEADLINE_EXCEEDED",
                        format!(
                            "The job ran longer than {} seconds and was stopped{during}; narrow its selector or limits, or raise jobDeadlineSeconds",
                            self.config.deadline_seconds
                        ),
                    );
                    self.jobs.fail_interrupted(workspace_id, id, &failure, principal, &none)?;
                    return Ok(());
                }
            }
            if let Some(evidence) = child.exit_evidence() {
                let message = classify_worker_exit(&evidence).message;
                let message = match &record.progress {
                    None => message,
                    Some(progress) => format!("{message}; last progress: {}", progress.message.chars().take(160).collect::<String>()),
                };
                return Err(JobError::new("JOB_WORKER_EXIT", message));
            }
            self.clock.sleep(100, &none);
        }
    }

    fn dispatch(&self, child: &mut dyn WorkerProcess, job: &WorkerJob, reused: bool) -> JobResult<()> {
        child.send_job(job)?;
        loop {
            match child.next_event(ACCEPT_TIMEOUT_MS) {
                WorkerEvent::Idle => continue,
                WorkerEvent::Accepted => return Ok(()),
                WorkerEvent::Exited => {
                    let evidence = child.exit_evidence();
                    return Err(if reused {
                        JobError::new("REQUEST_LEASE_HANDOFF_LOST", "The warm worker stopped before it received the job")
                    } else {
                        let code = evidence.as_ref().and_then(|evidence| evidence.code).map_or("none".to_owned(), |code| code.to_string());
                        let signal = evidence.and_then(|evidence| evidence.signal).unwrap_or_else(|| "none".to_owned());
                        JobError::new(
                            "JOB_WORKER_STARTUP_EXIT",
                            format!("The worker exited before completing its startup handshake (phase waiting_for_acceptance, exit {code}, signal {signal})"),
                        )
                    });
                }
                WorkerEvent::Timeout => {
                    return Err(JobError::new("JOB_WORKER_ACCEPT_TIMEOUT", "The worker did not acknowledge receipt within its startup window"));
                }
                WorkerEvent::Ready => return Err(JobError::new("JOB_WORKER_PROTOCOL", "The worker did not acknowledge the dispatched job")),
            }
        }
    }

    /// After a job, waits briefly for the worker to report itself idle, takes its capacity slot
    /// back and keeps it for the next job. A worker that does not report idle is left to exit.
    fn keep_warm(&self, mut child: Box<dyn WorkerProcess>, lease: &mut CapacityLease, workspace_id: &str) {
        if !child.usable() {
            return;
        }
        loop {
            match child.next_event(IDLE_REPORT_WAIT_MS) {
                WorkerEvent::Idle => break,
                WorkerEvent::Accepted | WorkerEvent::Ready => continue,
                WorkerEvent::Exited | WorkerEvent::Timeout => {
                    child.disconnect();
                    return;
                }
            }
        }
        if !child.usable() || lease.reclaim_from_process().is_err() {
            child.disconnect();
            return;
        }
        let mut state = self.state.lock().expect("host state lock");
        state.scanned.entry(workspace_id.to_owned()).or_default().insert(child.pid());
        state.idle.push(IdleWorker { process: child });
    }

    /// Lets every idle warm worker exit; a busy one finishes its job first.
    pub fn release_idle_workers(&self) {
        let mut state = self.state.lock().expect("host state lock");
        for mut worker in state.idle.drain(..) {
            worker.process.disconnect();
        }
    }

    /// An idle warm worker for a job on `workspace_id`: the one that ran the workspace's last
    /// job, which holds its newest scan and index, else the most recently used one that scanned
    /// the workspace before, else the most recently used one. A reused index is still checked
    /// against the files (D-98).
    fn take_idle_worker(&self, workspace_id: Option<&str>) -> Option<Box<dyn WorkerProcess>> {
        let mut state = self.state.lock().expect("host state lock");
        let preferred = workspace_id.and_then(|workspace| state.workspace_workers.get(workspace).map(|(pid, _)| *pid));
        if let Some(pid) = preferred
            && let Some(position) = state.idle.iter().position(|worker| worker.process.pid() == pid)
        {
            let mut worker = state.idle.remove(position);
            if worker.process.usable() {
                return Some(worker.process);
            }
        }
        if let Some(workspace) = workspace_id
            && let Some(scanned) = state.scanned.get(workspace).cloned()
        {
            for index in (0..state.idle.len()).rev() {
                if scanned.contains(&state.idle[index].process.pid()) {
                    let mut worker = state.idle.remove(index);
                    if worker.process.usable() {
                        return Some(worker.process);
                    }
                }
            }
        }
        while let Some(mut worker) = state.idle.pop() {
            if worker.process.usable() {
                return Some(worker.process);
            }
        }
        None
    }

    fn idle_scanned_worker_exists(&self, workspace_id: &str) -> bool {
        let mut state = self.state.lock().expect("host state lock");
        let scanned = state.scanned.get(workspace_id).cloned().unwrap_or_default();
        state.idle.iter_mut().any(|worker| scanned.contains(&worker.process.pid()) && worker.process.usable())
    }

    /// Waits, at most `limit_ms`, while the worker that last ran a rewrite on the workspace is
    /// still busy with it (typically the after-edit check of a rewrite that answered early).
    /// Returns whether a worker with a scan of the workspace is idle now. No wait happens when
    /// another idle worker scanned the workspace before, and a read that is still running is not
    /// waited for.
    fn await_workspace_worker(&self, workspace_id: &str, limit_ms: u64) -> bool {
        let newest = self.state.lock().expect("host state lock").workspace_workers.get(workspace_id).copied();
        let Some((pid, mutation)) = newest else { return false };
        let none = CancelToken::new();
        let started = self.clock.now_ms();
        loop {
            {
                let mut state = self.state.lock().expect("host state lock");
                if let Some(worker) = state.idle.iter_mut().find(|worker| worker.process.pid() == pid) {
                    return worker.process.usable();
                }
            }
            if self.idle_scanned_worker_exists(workspace_id) {
                return true;
            }
            if !mutation {
                return false;
            }
            if self.clock.now_ms() - started >= limit_ms as i64 {
                return false;
            }
            // The busy worker is owned by the launcher running its job; once that finishes it is
            // either parked (found above) or gone.
            self.clock.sleep(50, &none);
        }
    }
}

/// Keeps the newest worker logs and drops older ones; a recent log may belong to a running worker.
pub fn prune_worker_logs(log_root: &std::path::Path, now_ms: i64) {
    let Ok(entries) = std::fs::read_dir(log_root) else { return };
    let mut logs: Vec<(String, i64)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("worker-") && name.ends_with(".log")) {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64;
            Some((name, modified))
        })
        .collect();
    logs.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    let cutoff = now_ms - 10 * 60_000;
    for (name, modified) in logs.into_iter().skip(RETAINED_STDERR_LOGS) {
        if modified < cutoff {
            let _ = std::fs::remove_file(log_root.join(name));
        }
    }
}

fn read_tail(file: &std::path::Path) -> String {
    let Ok(mut handle) = std::fs::File::open(file) else { return String::new() };
    let Ok(size) = handle.metadata().map(|metadata| metadata.len()) else { return String::new() };
    let length = size.min(STDERR_TAIL_BYTES);
    if handle.seek(SeekFrom::Start(size - length)).is_err() {
        return String::new();
    }
    let mut buffer = Vec::new();
    if handle.take(length).read_to_end(&mut buffer).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

/// A worker that is a child process of this one, talking over its standard input and output.
pub struct ChildWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    events: Receiver<WorkerEvent>,
    stderr_log: PathBuf,
    log_root: PathBuf,
    heap_limit_mib: Option<u64>,
    stopped_by_host: bool,
    evidence: Option<WorkerExitEvidence>,
}

/// Starts [`ChildWorker`]s from one program and argument list.
pub struct ChildWorkerLauncher {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub log_root: PathBuf,
    pub clock: Arc<dyn Clock>,
}

impl ChildWorkerLauncher {
    const STARTUP_MS: u64 = 30_000;
}

impl WorkerLauncher for ChildWorkerLauncher {
    fn start(&self, heap_limit_mib: Option<u64>) -> JobResult<Box<dyn WorkerProcess>> {
        std::fs::create_dir_all(&self.log_root).map_err(|error| JobError::io("the worker log folder cannot be created", &error))?;
        prune_worker_logs(&self.log_root, self.clock.now_ms());
        let sequence = crate::fsutil::secure_id("worker");
        let stderr_log = self.log_root.join(format!("worker-{}-{sequence}.log", std::process::id()));
        let stderr = std::fs::File::create(&stderr_log).map_err(|error| JobError::io("the worker log cannot be created", &error))?;
        let mut command = Command::new(&self.program);
        command.args(&self.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::from(stderr));
        if let Some(heap) = heap_limit_mib {
            command.env("HOI4_WORKER_MAX_HEAP_MIB", heap.to_string());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child =
            command.spawn().map_err(|error| JobError::new("JOB_WORKER_STARTUP_EXIT", format!("The worker could not be started ({:?})", error.kind())))?;
        let stdout = child.stdout.take().expect("stdout piped");
        let stdin = child.stdin.take();
        let (sender, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let event =
                    match serde_json::from_str::<Value>(&line).ok().and_then(|value| value.get("type").and_then(Value::as_str).map(str::to_owned)).as_deref() {
                        Some("ready") => WorkerEvent::Ready,
                        Some("accepted") => WorkerEvent::Accepted,
                        Some("idle") => WorkerEvent::Idle,
                        _ => continue,
                    };
                if sender.send(event).is_err() {
                    return;
                }
            }
            let _ = sender.send(WorkerEvent::Exited);
        });
        let mut worker =
            ChildWorker { child, stdin, events, stderr_log, log_root: self.log_root.clone(), heap_limit_mib, stopped_by_host: false, evidence: None };
        match worker.next_event(Self::STARTUP_MS) {
            WorkerEvent::Ready => Ok(Box::new(worker)),
            WorkerEvent::Exited => {
                let evidence = worker.exit_evidence();
                let code = evidence.as_ref().and_then(|evidence| evidence.code).map_or("none".to_owned(), |code| code.to_string());
                let signal = evidence.and_then(|evidence| evidence.signal).unwrap_or_else(|| "none".to_owned());
                Err(JobError::new(
                    "JOB_WORKER_STARTUP_EXIT",
                    format!("The worker exited before completing its startup handshake (phase waiting_for_ready, exit {code}, signal {signal})"),
                ))
            }
            _ => {
                worker.kill();
                Err(JobError::new("JOB_WORKER_PROTOCOL", "The worker did not provide its readiness handshake"))
            }
        }
    }
}

impl ChildWorker {
    fn reap(&mut self) -> Option<WorkerExitEvidence> {
        if let Some(evidence) = &self.evidence {
            return Some(evidence.clone());
        }
        let status = self.child.try_wait().ok().flatten()?;
        let evidence = WorkerExitEvidence {
            code: status.code().map(i64::from),
            signal: signal_name(&status),
            stderr_tail: read_tail(&self.stderr_log),
            stopped_by_host: self.stopped_by_host,
            heap_limit_mib: self.heap_limit_mib,
        };
        let unexpected = !evidence.stopped_by_host && (evidence.signal.is_some() || evidence.code.is_some_and(|code| code != 0));
        if unexpected {
            prune_worker_logs(&self.log_root, crate::clock::SystemClock.now_ms());
        } else {
            let _ = std::fs::remove_file(&self.stderr_log);
        }
        self.evidence = Some(evidence.clone());
        Some(evidence)
    }
}

#[cfg(unix)]
fn signal_name(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(|signal| match signal {
        6 => "SIGABRT".to_owned(),
        7 => "SIGBUS".to_owned(),
        8 => "SIGFPE".to_owned(),
        9 => "SIGKILL".to_owned(),
        11 => "SIGSEGV".to_owned(),
        15 => "SIGTERM".to_owned(),
        4 => "SIGILL".to_owned(),
        other => format!("SIG{other}"),
    })
}

#[cfg(not(unix))]
fn signal_name(_status: &std::process::ExitStatus) -> Option<String> {
    None
}

impl WorkerProcess for ChildWorker {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn usable(&mut self) -> bool {
        self.stdin.is_some() && self.reap().is_none()
    }

    fn send_job(&mut self, job: &WorkerJob) -> JobResult<()> {
        let mut message = json!({ "type": "job", "workspaceId": job.workspace_id, "jobId": job.job_id });
        if let Some(principal) = &job.principal {
            message["principal"] = json!(principal);
        }
        let stdin = self.stdin.as_mut().ok_or_else(|| JobError::new("JOB_WORKER_PROTOCOL", "The worker channel is closed"))?;
        writeln!(stdin, "{message}").and_then(|()| stdin.flush()).map_err(|_| JobError::new("JOB_WORKER_PROTOCOL", "The worker channel is closed"))
    }

    fn next_event(&mut self, timeout_ms: u64) -> WorkerEvent {
        match self.events.recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => WorkerEvent::Timeout,
            Err(RecvTimeoutError::Disconnected) => WorkerEvent::Exited,
        }
    }

    fn exit_evidence(&mut self) -> Option<WorkerExitEvidence> {
        if let Some(evidence) = self.reap() {
            return Some(evidence);
        }
        None
    }

    fn kill(&mut self) {
        if self.reap().is_some() {
            return;
        }
        self.stopped_by_host = true;
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = self.reap();
    }

    fn disconnect(&mut self) {
        self.stdin = None;
    }
}

/// The body of a worker process: reads job lines from `input`, runs each through `run_job` and
/// reports `ready`, `accepted` and `idle` on `output`. Returns the process exit code.
///
/// A worker runs one job at a time. After a job it stays warm while its host keeps the channel
/// open; it exits when the host disconnects, after a failed job (state of unknown health) or when
/// `reuse` says the process is too large to serve another job. A host that leaves while a job
/// runs does not cancel it.
pub fn worker_main(input: impl BufRead, mut output: impl Write, run_job: impl Fn(&WorkerJob) -> Result<(), JobError>, reuse: impl Fn() -> bool) -> i32 {
    let mut emit = |kind: &str| {
        let _ = writeln!(output, "{}", json!({ "type": kind }));
        let _ = output.flush();
    };
    emit("ready");
    for line in input.lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
        if value.get("type").and_then(Value::as_str) != Some("job") {
            continue;
        }
        let (Some(workspace_id), Some(job_id)) = (value.get("workspaceId").and_then(Value::as_str), value.get("jobId").and_then(Value::as_str)) else {
            continue;
        };
        let job = WorkerJob {
            workspace_id: workspace_id.to_owned(),
            job_id: job_id.to_owned(),
            principal: value.get("principal").and_then(Value::as_str).map(str::to_owned),
        };
        emit("accepted");
        if let Err(error) = run_job(&job) {
            // The host reads this line back to tell an uncaught job error from a memory failure.
            eprint!("{}", worker_error_marker(Some(&error.code)));
            return 1;
        }
        if !reuse() {
            return 0;
        }
        emit("idle");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capacity::CapacityOptions;
    use crate::clock::FakeClock;
    use crate::record::{JobRequest, JobScope, JobUpdate};
    use crate::service::WorkspaceAccess;
    use crate::store::{JobStore, JournalAuth, StoreOptions};
    use serde_json::Map;
    use std::collections::VecDeque;

    struct Auth;
    impl JournalAuth for Auth {
        fn authenticate_canonical(&self, canonical: &str) -> JobResult<String> {
            Ok(hoi4_core::canonical::sha256_hex(canonical.as_bytes()))
        }
        fn verify_canonical(&self, canonical: &str, tag: &str) -> bool {
            hoi4_core::canonical::sha256_hex(canonical.as_bytes()) == tag
        }
    }

    struct Access;
    impl WorkspaceAccess for Access {
        fn job_scope(&self, workspace_id: &str, principal: Option<&str>) -> JobResult<JobScope> {
            Ok(JobScope {
                workspace_id: workspace_id.into(),
                workspace_identity: "a".repeat(64),
                root_fingerprint: "a".repeat(64),
                principal: principal.map(str::to_owned),
            })
        }
        fn write_enabled(&self, _: &str, _: Option<&str>) -> JobResult<bool> {
            Ok(true)
        }
        fn workspace_ids(&self, _: Option<&str>) -> Vec<String> {
            vec!["ws".into()]
        }
    }

    /// A real, idle process: capacity hand-off needs a live pid that is not ours. The test binary
    /// started with the ignored `sleeper` test sleeps until it is killed.
    #[test]
    #[ignore = "helper process for the worker host tests"]
    fn sleeper() {
        std::thread::sleep(Duration::from_secs(120));
    }

    fn helper_process() -> Child {
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "worker_host::tests::sleeper"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    type JobHook = Box<dyn FnMut(&WorkerJob) + Send>;

    struct Scripted {
        pid: u32,
        events: VecDeque<WorkerEvent>,
        exit: Option<WorkerExitEvidence>,
        on_job: JobHook,
        killed: Arc<Mutex<Vec<u32>>>,
    }

    impl WorkerProcess for Scripted {
        fn pid(&self) -> u32 {
            self.pid
        }
        fn usable(&mut self) -> bool {
            self.exit.is_none()
        }
        fn send_job(&mut self, job: &WorkerJob) -> JobResult<()> {
            (self.on_job)(job);
            Ok(())
        }
        fn next_event(&mut self, _timeout_ms: u64) -> WorkerEvent {
            self.events.pop_front().unwrap_or(WorkerEvent::Timeout)
        }
        fn exit_evidence(&mut self) -> Option<WorkerExitEvidence> {
            self.exit.clone()
        }
        fn kill(&mut self) {
            self.killed.lock().unwrap().push(self.pid);
            self.exit = Some(WorkerExitEvidence {
                code: None,
                signal: Some("SIGKILL".into()),
                stderr_tail: String::new(),
                stopped_by_host: true,
                heap_limit_mib: None,
            });
        }
        fn disconnect(&mut self) {}
    }

    type Make = Box<dyn FnMut() -> JobResult<Box<dyn WorkerProcess>> + Send>;
    struct Launcher {
        make: Mutex<Make>,
        starts: Mutex<u32>,
    }
    impl WorkerLauncher for Launcher {
        fn start(&self, _heap: Option<u64>) -> JobResult<Box<dyn WorkerProcess>> {
            *self.starts.lock().unwrap() += 1;
            (self.make.lock().unwrap())()
        }
    }

    struct Fixture {
        root: tempfile::TempDir,
        jobs: Arc<JobService>,
        clock: Arc<FakeClock>,
        helper: Child,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.helper.kill();
            let _ = self.helper.wait();
        }
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(1_800_000_000_000, 5_000);
        let store = JobStore::open_with(root.path(), Arc::new(Auth), "4.22.3", StoreOptions { clock: clock.clone(), ..StoreOptions::default() }).unwrap();
        Fixture { jobs: Arc::new(JobService::new(store, Arc::new(Access))), clock, helper: helper_process(), root }
    }

    fn request(tool: &str, mutation: bool) -> JobRequest {
        JobRequest { tool_name: tool.into(), arguments: Map::new(), mutation, request_key: None, protocol_task: None }
    }

    fn host(fixture: &Fixture, launcher: Arc<dyn WorkerLauncher>, idle_seconds: u64) -> JobWorkerHost {
        let capacity = Arc::new(SharedRequestCapacity::new(
            Some(fixture.root.path().join("workers")),
            2,
            CapacityOptions { clock: fixture.clock.clone(), ..CapacityOptions::default() },
        ));
        JobWorkerHost::new(
            fixture.jobs.clone(),
            capacity,
            RequestScheduler::new(2),
            launcher,
            WorkerHostConfig { deadline_seconds: 5, cancel_grace_seconds: 1, idle_seconds, ..WorkerHostConfig::default() },
        )
    }

    fn launcher_of(make: impl FnMut() -> JobResult<Box<dyn WorkerProcess>> + Send + 'static) -> Arc<Launcher> {
        Arc::new(Launcher { make: Mutex::new(Box::new(make)), starts: Mutex::new(0) })
    }

    fn worker(pid: u32, events: &[WorkerEvent], killed: &Arc<Mutex<Vec<u32>>>, on_job: JobHook) -> Box<dyn WorkerProcess> {
        Box::new(Scripted { pid, events: events.iter().copied().collect(), exit: None, on_job, killed: killed.clone() })
    }

    /// What a healthy worker does with a job: claim it and publish a result.
    fn complete_job(jobs: Arc<JobService>) -> JobHook {
        Box::new(move |job| {
            let scope = jobs.scope(&job.workspace_id, None).unwrap();
            let owner = crate::store::current_job_owner();
            let none = CancelToken::new();
            let _ = jobs.store().claim(&scope, &job.job_id, &owner, &none);
            let patch = JobUpdate { status: Some(JobStatus::Completed), result: Some(Map::new()), ..JobUpdate::default() };
            let _ = jobs.store().update_owned(&scope, &job.job_id, &owner.token, &patch, &none);
        })
    }

    #[test]
    fn rejects_a_tool_that_is_not_a_domain_tool() {
        let fixture = fixture();
        let (record, _) = fixture.jobs.submit("ws", &request("hoi4.mod_index", false), None, &CancelToken::new()).unwrap();
        let launcher = launcher_of(|| Err(JobError::new("X", "no")));
        let error = host(&fixture, launcher.clone(), 0).run("ws", &record.id, None).unwrap_err();
        assert_eq!(error.code, "JOB_OPERATION_UNAVAILABLE");
        assert_eq!(*launcher.starts.lock().unwrap(), 0);
    }

    #[test]
    fn runs_a_job_to_its_terminal_record_through_a_worker() {
        let fixture = fixture();
        let (record, _) = fixture.jobs.submit("ws", &request("hoi4.event_inspect", false), None, &CancelToken::new()).unwrap();
        let killed = Arc::new(Mutex::new(Vec::new()));
        let (jobs, pid) = (fixture.jobs.clone(), fixture.helper.id());
        let killed_for_worker = killed.clone();
        let launcher = launcher_of(move || Ok(worker(pid, &[WorkerEvent::Accepted], &killed_for_worker, complete_job(jobs.clone()))));
        let done = host(&fixture, launcher, 0).run("ws", &record.id, None).unwrap();
        assert_eq!(done.status, JobStatus::Completed);
        assert!(killed.lock().unwrap().is_empty());
    }

    #[test]
    fn fails_the_job_when_the_worker_never_acknowledges_receipt() {
        let fixture = fixture();
        let (record, _) = fixture.jobs.submit("ws", &request("hoi4.event_inspect", false), None, &CancelToken::new()).unwrap();
        let killed = Arc::new(Mutex::new(Vec::new()));
        let pid = fixture.helper.id();
        let launcher = launcher_of(move || Ok(worker(pid, &[], &killed, Box::new(|_| {}))));
        let done = host(&fixture, launcher, 0).run("ws", &record.id, None).unwrap();
        assert_eq!(done.status, JobStatus::Failed);
        assert_eq!(done.failure.unwrap().code, "JOB_WORKER_ACCEPT_TIMEOUT");
    }

    #[test]
    fn stops_an_overdue_read_and_records_the_deadline() {
        let fixture = fixture();
        let (record, _) = fixture.jobs.submit("ws", &request("hoi4.event_inspect", false), None, &CancelToken::new()).unwrap();
        let killed = Arc::new(Mutex::new(Vec::new()));
        let (pid, killed_for_worker) = (fixture.helper.id(), killed.clone());
        let launcher = launcher_of(move || Ok(worker(pid, &[WorkerEvent::Accepted], &killed_for_worker, Box::new(|_| {}))));
        let done = host(&fixture, launcher, 0).run("ws", &record.id, None).unwrap();
        assert_eq!(done.status, JobStatus::Failed);
        assert_eq!(done.failure.unwrap().code, "JOB_DEADLINE_EXCEEDED");
        assert_eq!(*killed.lock().unwrap(), vec![fixture.helper.id()]);
        // The fake clock moved by the supervision sleeps only; the loop is bounded by the cap.
        assert!(fixture.clock.sleeps() < 5_000);
    }

    #[test]
    fn never_stops_a_rewrite_and_reports_a_worker_that_vanished() {
        let fixture = fixture();
        let (record, _) = fixture
            .jobs
            .submit("ws", &JobRequest { request_key: Some("rewrite".into()), ..request("hoi4.event_write", true) }, None, &CancelToken::new())
            .unwrap();
        let killed = Arc::new(Mutex::new(Vec::new()));
        let (pid, killed_for_worker) = (fixture.helper.id(), killed.clone());
        let launcher = launcher_of(move || {
            let mut process =
                Scripted { pid, events: VecDeque::from([WorkerEvent::Accepted]), exit: None, on_job: Box::new(|_| {}), killed: killed_for_worker.clone() };
            // The worker dies after accepting: a native crash.
            process.exit = Some(WorkerExitEvidence {
                code: Some(0xc000_0005_u32 as i64),
                signal: None,
                stderr_tail: String::new(),
                stopped_by_host: false,
                heap_limit_mib: None,
            });
            Ok(Box::new(process) as Box<dyn WorkerProcess>)
        });
        let done = host(&fixture, launcher, 0).run("ws", &record.id, None).unwrap();
        assert_eq!(done.status, JobStatus::Failed);
        let failure = done.failure.unwrap();
        assert_eq!(failure.code, "JOB_WORKER_EXIT");
        assert!(failure.message.contains("crashed in native code"));
        assert!(killed.lock().unwrap().is_empty());
    }

    #[test]
    fn reuses_the_warm_worker_of_the_workspace() {
        let fixture = fixture();
        let killed = Arc::new(Mutex::new(Vec::new()));
        let (jobs, pid) = (fixture.jobs.clone(), fixture.helper.id());
        let launcher = launcher_of(move || {
            Ok(worker(pid, &[WorkerEvent::Accepted, WorkerEvent::Idle, WorkerEvent::Accepted, WorkerEvent::Idle], &killed, complete_job(jobs.clone())))
        });
        let host = host(&fixture, launcher.clone(), 60);
        let first = fixture.jobs.submit("ws", &request("hoi4.event_inspect", false), None, &CancelToken::new()).unwrap().0;
        assert_eq!(host.run("ws", &first.id, None).unwrap().status, JobStatus::Completed);
        let mut second = request("hoi4.event_inspect", false);
        second.request_key = Some("again".into());
        let second = fixture.jobs.submit("ws", &second, None, &CancelToken::new()).unwrap().0;
        assert_eq!(host.run("ws", &second.id, None).unwrap().status, JobStatus::Completed);
        assert_eq!(*launcher.starts.lock().unwrap(), 1, "the second job reused the parked worker");
    }

    #[test]
    fn a_worker_main_reports_ready_accepted_and_idle_and_exits_when_the_host_leaves() {
        let input = std::io::Cursor::new("{\"type\":\"job\",\"workspaceId\":\"ws\",\"jobId\":\"job_x\"}\n");
        let mut output = Vec::new();
        let seen = Mutex::new(Vec::new());
        let code = worker_main(
            input,
            &mut output,
            |job| {
                seen.lock().unwrap().push(job.job_id.clone());
                Ok(())
            },
            || true,
        );
        assert_eq!(code, 0);
        assert_eq!(String::from_utf8(output).unwrap(), "{\"type\":\"ready\"}\n{\"type\":\"accepted\"}\n{\"type\":\"idle\"}\n");
        assert_eq!(*seen.lock().unwrap(), vec!["job_x".to_owned()]);
    }

    #[test]
    fn a_failed_job_ends_its_worker() {
        let input = std::io::Cursor::new(
            "{\"type\":\"job\",\"workspaceId\":\"ws\",\"jobId\":\"job_x\"}\n{\"type\":\"job\",\"workspaceId\":\"ws\",\"jobId\":\"job_y\"}\n",
        );
        let mut output = Vec::new();
        let code = worker_main(input, &mut output, |_| Err(JobError::new("JOB_EXECUTION_FAILED", "x")), || true);
        assert_eq!(code, 1);
        assert!(!String::from_utf8(output).unwrap().contains("idle"));
    }

    #[test]
    fn names_a_path_free_failure_for_native_codes() {
        let error = JobError::aborted("x");
        assert_eq!(worker_failure(&error, Some("ENOENT"), WorkerStage::Startup).code, "JOB_WORKER_ENOENT");
        assert_eq!(worker_failure(&error, Some("C:\\secret"), WorkerStage::Startup).code, "JOB_WORKER_FAILED");
        assert_eq!(worker_failure(&JobError::new("JOB_WORKER_EXIT", "m"), None, WorkerStage::Supervision).code, "JOB_WORKER_EXIT");
    }
}
