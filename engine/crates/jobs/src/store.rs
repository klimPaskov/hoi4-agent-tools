//! The durable job store: one authenticated JSON record per job, replaced atomically.
//!
//! Adapted from `src/hoi4_agent_tools/core/job-store.ts` (`JobStore`, `currentJobOwner`,
//! `jobOwnerLiveness`, `publishJobRecord`), commit `b55a8aad`. The folder layout
//! (`<state>/jobs/<scope hash>/<job id>.json`), the record bytes, the HMAC and the job ids are the
//! TypeScript ones, so each server reads the other's records.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use hoi4_core::canonical::{canonical_json, hash_canonical};
use hoi4_core::plan::Refusal;
use hoi4_os::{ProcessState, process_state};
use hoi4_txn::ServerState;
use hoi4_txn::paths::contained_generated_path;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::capacity::{CapacityOptions, SharedRequestCapacity};
use crate::clock::{CancelToken, Clock, SystemClock, iso_from_ms};
use crate::error::{JobError, JobResult};
use crate::fsutil::{DEFAULT_SHARING_ATTEMPTS, assert_unlinked, create_new_private, create_private_directories, retry_windows_sharing, secure_id};
use crate::record::{JobOwner, JobRecord, JobRequest, JobScope, JobStatus, JobUpdate, is_digest, is_job_id, job_request_hash, job_retention_expired};

const JOB_STORE_LOCK_WAIT_MS: i64 = 120_000;
const JOB_STORE_LEASE_MAX_AGE_MS: i64 = 600_000;
/// The default byte budget of one record.
pub const DEFAULT_MAX_RECORD_BYTES: usize = 4 * 1024 * 1024;

/// Authenticates canonical JSON with the server's journal key.
pub trait JournalAuth: Send + Sync {
    fn authenticate_canonical(&self, canonical: &str) -> JobResult<String>;
    fn verify_canonical(&self, canonical: &str, tag: &str) -> bool;
}

impl JournalAuth for ServerState {
    fn authenticate_canonical(&self, canonical: &str) -> JobResult<String> {
        ServerState::authenticate_canonical(self, canonical).map_err(|refusal: Refusal| JobError::from(refusal))
    }

    fn verify_canonical(&self, canonical: &str, tag: &str) -> bool {
        ServerState::verify_canonical(self, canonical, tag)
    }
}

/// Opens the server state of `root`, reading the journal key from `journal-hmac.key` (32 bytes,
/// private to the owner) as the TypeScript server does. The key is never sent between processes.
pub fn open_server_state(root: &Path) -> JobResult<ServerState> {
    let key_path = root.join("journal-hmac.key");
    let unavailable = || JobError::new("SERVER_STATE_KEY_INVALID", "Server journal authentication key is unavailable");
    let metadata = fs::symlink_metadata(&key_path).map_err(|_| unavailable())?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() != 32 {
        return Err(JobError::new("SERVER_STATE_KEY_INVALID", "Server journal authentication key is invalid"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o777 != 0o600 {
            return Err(JobError::new("SERVER_STATE_KEY_PERMISSIONS", "Server journal authentication key permissions must be 0600"));
        }
    }
    let bytes = fs::read(&key_path).map_err(|_| unavailable())?;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    ServerState::open(root, &hex).map_err(JobError::from)
}

/// Options of a store.
#[derive(Clone)]
pub struct StoreOptions {
    pub max_record_bytes: usize,
    pub clock: Arc<dyn Clock>,
    pub windows: bool,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self { max_record_bytes: DEFAULT_MAX_RECORD_BYTES, clock: Arc::new(SystemClock), windows: cfg!(windows) }
    }
}

struct Inner {
    auth: Arc<dyn JournalAuth>,
    root: PathBuf,
    lock: SharedRequestCapacity,
    tool_version: String,
    options: StoreOptions,
}

/// Internal durable job records. Callers get their scopes from the authorized workspace resolver.
#[derive(Clone)]
pub struct JobStore {
    inner: Arc<Inner>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    record: JobRecord,
    authentication_tag: String,
}

fn process_start_ms() -> i64 {
    static START: OnceLock<i64> = OnceLock::new();
    *START.get_or_init(|| SystemClock.now_ms())
}

/// The execution attempt of this process. `processStartedAt` is the time this crate first ran in
/// the process, which is informational: liveness is judged by pid and host.
pub fn current_job_owner() -> JobOwner {
    JobOwner {
        token: secure_id("worker"),
        pid: u64::from(std::process::id()),
        host: hoi4_os::hostname().unwrap_or_default().to_lowercase(),
        process_started_at: iso_from_ms(process_start_ms()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerLiveness {
    Alive,
    Dead,
    Unknown,
}

/// Whether the process that owns a job still runs. Another host's owner is `Unknown`.
pub fn job_owner_liveness(owner: &JobOwner) -> OwnerLiveness {
    if owner.host != hoi4_os::hostname().unwrap_or_default().to_lowercase() {
        return OwnerLiveness::Unknown;
    }
    let Ok(pid) = u32::try_from(owner.pid) else { return OwnerLiveness::Unknown };
    match process_state(pid) {
        ProcessState::Alive => OwnerLiveness::Alive,
        ProcessState::Dead => OwnerLiveness::Dead,
        ProcessState::Unknown => OwnerLiveness::Unknown,
    }
}

fn io_error(context: &str, error: &io::Error) -> JobError {
    JobError::io(context, error)
}

impl JobStore {
    /// Opens the store under `state_root`, creating its folder.
    pub fn open(state_root: &Path, auth: Arc<dyn JournalAuth>, tool_version: &str) -> JobResult<Self> {
        Self::open_with(state_root, auth, tool_version, StoreOptions::default())
    }

    pub fn open_with(state_root: &Path, auth: Arc<dyn JournalAuth>, tool_version: &str, options: StoreOptions) -> JobResult<Self> {
        if options.max_record_bytes < 1024 {
            return Err(JobError::new("JOB_RECORD_BUDGET_INVALID", "Job record budget must be an integer of at least 1024 bytes"));
        }
        assert_unlinked(&state_root.join("jobs"))?;
        let root = contained_generated_path(state_root, &["jobs"])?;
        create_private_directories(&root).map_err(|error| io_error("job storage cannot be created", &error))?;
        assert_unlinked(&state_root.join("jobs"))?;
        contained_generated_path(state_root, &["jobs"])?;
        // Store operations hold the lock briefly, so an old lease is a crashed holder's even
        // when its pid now belongs to another process.
        let capacity_options = CapacityOptions {
            lease_max_age_ms: Some(JOB_STORE_LEASE_MAX_AGE_MS),
            clock: options.clock.clone(),
            windows: options.windows,
            ..CapacityOptions::default()
        };
        let lock = SharedRequestCapacity::new(Some(root.clone()), 1, capacity_options);
        Ok(Self { inner: Arc::new(Inner { auth, root, lock, tool_version: tool_version.to_owned(), options }) })
    }

    pub fn tool_version(&self) -> &str {
        &self.inner.tool_version
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.options.clock
    }

    pub fn now_iso(&self) -> String {
        iso_from_ms(self.clock().now_ms())
    }

    /// Runs under the store lock, waiting at most two minutes for it. A lock left by a crashed
    /// process whose pid was reused looks held forever; a bounded wait reports it instead of
    /// hanging every job operation. The bound never interrupts the locked action.
    fn locked<T>(&self, cancel: &CancelToken, action: impl FnOnce() -> JobResult<T>) -> JobResult<T> {
        let deadline = self.clock().now_ms() + JOB_STORE_LOCK_WAIT_MS;
        match self.inner.lock.run_until(cancel, Some(deadline), |_lease| action()) {
            Err(error) if error.code == "REQUEST_WAIT_TIMEOUT" => Err(JobError::new(
                "JOB_STORE_BUSY",
                format!("The job store lock stayed held for {} seconds; a crashed server process may still hold it", JOB_STORE_LOCK_WAIT_MS / 1000),
            )),
            other => other,
        }
    }

    /// Records a job, or returns the one already recorded for the same scope and request key.
    pub fn submit(&self, scope: &JobScope, request: &JobRequest, cancel: &CancelToken) -> JobResult<(JobRecord, bool)> {
        scope.validate()?;
        request.validate()?;
        let request_hash = job_request_hash(scope, request, &self.inner.tool_version);
        // A caller-chosen retry key is not entropy. Keep the namespace stable across restarts
        // while separating public job ids from journal authentication and other HMAC uses.
        let key = request.request_key.clone().unwrap_or_else(|| secure_id("request"));
        let id_tag = self.inner.auth.authenticate_canonical(&canonical_json(&json!({ "kind": "job-id.v2", "scope": scope, "key": key })))?;
        let id = format!("job_{id_tag}");
        let legacy_id = request.request_key.as_ref().map(|key| format!("job_{}", hash_canonical(&json!({ "scope": scope, "key": key }))));
        self.locked(cancel, || {
            let current = self.read(scope, &id)?;
            // Never lose an authenticated retry receipt merely because its identifier predates
            // secret-derived ids. Read both under the publication lock and fail closed on damage.
            let legacy = match &legacy_id {
                Some(legacy_id) => self.read(scope, legacy_id)?,
                None => None,
            };
            if current.is_some() && legacy.is_some() {
                return Err(JobError::new("JOB_REQUEST_KEY_AMBIGUOUS", "The request key has multiple retained execution records; neither can be replayed"));
            }
            if let Some(existing) = current.or(legacy) {
                if existing.request_hash != request_hash {
                    return Err(JobError::new("JOB_REQUEST_KEY_CONFLICT", "The request key is already bound to different inputs or a different tool version"));
                }
                let now = self.clock().now_ms();
                if let Some(task) = &request.protocol_task
                    && existing.request.mutation
                    && job_retention_expired(&existing, now)
                {
                    // Renew only the protocol view on an exact authorized retry. Execution
                    // identity, timestamps, result, transaction and write recipe stay bound to
                    // the original work.
                    let mut renewed = existing.clone();
                    renewed.revision = existing.revision + 1;
                    renewed.task_visibility =
                        Some(crate::record::TaskVisibility { renewed_at: iso_from_ms(now), expires_at: task.ttl.map(|ttl| iso_from_ms(now + ttl as i64)) });
                    renewed.validate()?;
                    cancel.check()?;
                    self.write(&renewed)?;
                    return Ok((renewed, false));
                }
                return Ok((existing, false));
            }
            let now = self.now_iso();
            let record = JobRecord {
                version: 1,
                id: id.clone(),
                revision: 1,
                scope: scope.clone(),
                request: request.clone(),
                request_hash: request_hash.clone(),
                tool_version: self.inner.tool_version.clone(),
                status: JobStatus::Queued,
                created_at: now.clone(),
                updated_at: now,
                task_visibility: None,
                cancel_requested: false,
                owner: None,
                progress: None,
                transaction: None,
                write_recipe: None,
                checkpoint: None,
                result: None,
                early_result: None,
                failure: None,
            };
            record.validate()?;
            cancel.check()?;
            self.write(&record)?;
            Ok((record, true))
        })
    }

    pub fn get(&self, scope: &JobScope, id: &str, cancel: Option<&CancelToken>) -> JobResult<JobRecord> {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        scope.validate()?;
        if !is_job_id(id) {
            return Err(JobError::new("JOB_ID_INVALID", "The job id is malformed"));
        }
        let record = self.read(scope, id)?;
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        record.ok_or_else(|| JobError::new("JOB_NOT_FOUND", "No job exists in the authorized workspace and principal scope"))
    }

    /// Removes only an authenticated terminal record under the store lock.
    pub fn remove_terminal(&self, scope: &JobScope, id: &str, cancel: &CancelToken) -> JobResult<bool> {
        scope.validate()?;
        if !is_job_id(id) {
            return Err(JobError::new("JOB_ID_INVALID", "The job id is malformed"));
        }
        self.locked(cancel, || {
            let Some(record) = self.read(scope, id)? else { return Ok(false) };
            if !record.status.is_terminal() {
                return Err(JobError::new("JOB_STATE_CONFLICT", "Only a terminal job record can be removed by retention cleanup"));
            }
            let file = self.record_path(scope, id)?;
            match self.unlink(&file, cancel) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(io_error("a job record cannot be removed", &error)),
            }
        })
    }

    fn unlink(&self, file: &Path, cancel: &CancelToken) -> io::Result<()> {
        retry_windows_sharing(self.clock().as_ref(), cancel, self.inner.options.windows, DEFAULT_SHARING_ATTEMPTS, || fs::remove_file(file))
    }

    /// Claims execution once; an interrupted owner must be proven dead, never merely slow.
    pub fn claim(&self, scope: &JobScope, id: &str, owner: &JobOwner, cancel: &CancelToken) -> JobResult<(JobRecord, bool)> {
        self.locked(cancel, || {
            let current = self.get(scope, id, Some(cancel))?;
            if !matches!(current.status, JobStatus::Queued | JobStatus::Running | JobStatus::Reconciling) {
                return Err(JobError::new("JOB_TERMINAL", "The job already has a terminal outcome"));
            }
            let recovery = current.status != JobStatus::Queued;
            if recovery {
                let Some(previous) = &current.owner else {
                    return Err(JobError::new("JOB_OWNER_UNRESOLVED", "Interrupted job ownership has no verifiable process evidence"));
                };
                match job_owner_liveness(previous) {
                    OwnerLiveness::Dead => {}
                    OwnerLiveness::Alive => return Err(JobError::new("JOB_OWNER_ACTIVE", "The previous execution owner has not been proven stopped")),
                    OwnerLiveness::Unknown => return Err(JobError::new("JOB_OWNER_UNRESOLVED", "The previous execution owner has not been proven stopped")),
                }
            }
            let mut record = current.clone();
            record.owner = Some(owner.clone());
            record.status = if recovery {
                JobStatus::Reconciling
            } else if current.cancel_requested {
                JobStatus::Cancelled
            } else {
                JobStatus::Running
            };
            record.revision = current.revision + 1;
            record.updated_at = self.now_iso();
            record.validate()?;
            cancel.check()?;
            self.write(&record)?;
            Ok((record, recovery))
        })
    }

    /// Worker fencing: a stale execution token cannot publish progress, results or bindings.
    pub fn update_owned(&self, scope: &JobScope, id: &str, owner_token: &str, patch: &JobUpdate, cancel: &CancelToken) -> JobResult<JobRecord> {
        loop {
            cancel.check()?;
            let current = self.get(scope, id, Some(cancel))?;
            if current.owner.as_ref().map(|owner| owner.token.as_str()) != Some(owner_token) {
                return Err(JobError::new("JOB_OWNER_CHANGED", "The job is owned by another execution attempt"));
            }
            match self.update(scope, id, current.revision, patch, cancel) {
                Err(error) if error.code == "JOB_REVISION_CONFLICT" => continue,
                other => return other,
            }
        }
    }

    /// Bounded-memory stable-key pagination; only the requested scope is enumerated.
    pub fn list(&self, scope: &JobScope, after: Option<&str>, limit: Option<usize>, cancel: &CancelToken) -> JobResult<(Vec<JobRecord>, Option<String>)> {
        scope.validate()?;
        let limit = limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return Err(JobError::new("JOB_PAGE_INVALID", "Job page size must be between 1 and 100"));
        }
        if let Some(after) = after
            && !is_job_id(after)
        {
            return Err(JobError::new("JOB_ID_INVALID", "The job id is malformed"));
        }
        cancel.check()?;
        assert_unlinked(&self.inner.root)?;
        let scope_hash = scope.hash();
        assert_unlinked(&self.inner.root.join(&scope_hash))?;
        let directory = contained_generated_path(&self.inner.root, &[&scope_hash])?;
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), None)),
            Err(error) => return Err(io_error("the job scope cannot be listed", &error)),
        };
        let mut ids: Vec<String> = Vec::new();
        for entry in entries {
            cancel.check()?;
            let entry = entry.map_err(|error| io_error("the job scope cannot be listed", &error))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let file_type = entry.file_type().map_err(|error| io_error("the job scope cannot be listed", &error))?;
            if name.starts_with('.') && name.ends_with(".tmp") && file_type.is_file() {
                continue;
            }
            let id = name.strip_suffix(".json").unwrap_or(&name).to_owned();
            if !file_type.is_file() || file_type.is_symlink() || !name.ends_with(".json") || !is_job_id(&id) {
                return Err(JobError::new("JOB_RECORD_UNSAFE", "Job scope contains an invalid record entry"));
            }
            if after.is_some_and(|after| id.as_str() <= after) {
                continue;
            }
            let position = ids.iter().position(|value| value.as_str() > id.as_str()).unwrap_or(ids.len());
            ids.insert(position, id);
            if ids.len() > limit + 1 {
                ids.pop();
            }
        }
        let mut records = Vec::new();
        for id in ids.iter().take(limit) {
            records.push(self.get(scope, id, Some(cancel))?);
        }
        let next = if ids.len() > limit { records.last().map(|record| record.id.clone()) } else { None };
        Ok((records, next))
    }

    /// Applies a patch to the record at `expected_revision`.
    pub fn update(&self, scope: &JobScope, id: &str, expected_revision: u64, patch: &JobUpdate, cancel: &CancelToken) -> JobResult<JobRecord> {
        self.locked(cancel, || {
            let current = self.get(scope, id, Some(cancel))?;
            if current.revision != expected_revision {
                return Err(JobError::new("JOB_REVISION_CONFLICT", "Job state changed; retrieve its current revision before updating"));
            }
            if !current.status.may_become(patch.status.unwrap_or(current.status)) {
                return Err(JobError::new("JOB_STATE_CONFLICT", "The requested job state transition is not valid"));
            }
            if current.cancel_requested && patch.cancel_requested == Some(false) {
                return Err(JobError::new("JOB_STATE_CONFLICT", "A recorded cancellation request cannot be withdrawn"));
            }
            if let (Some(bound), Some(next)) = (&current.transaction, &patch.transaction)
                && bound != next
            {
                return Err(JobError::new("JOB_TRANSACTION_CONFLICT", "A job cannot be rebound to another transaction"));
            }
            if let (Some(bound), Some(next)) = (&current.write_recipe, &patch.write_recipe)
                && canonical_json(&Value::Object(bound.clone())) != canonical_json(&Value::Object(next.clone()))
            {
                return Err(JobError::new("JOB_WRITE_RECIPE_CONFLICT", "A job cannot replace its authenticated write result recipe"));
            }
            if let (Some(bound), Some(next)) = (&current.early_result, &patch.early_result)
                && canonical_json(&Value::Object(bound.clone())) != canonical_json(&Value::Object(next.clone()))
            {
                return Err(JobError::new("JOB_RESULT_CONFLICT", "A published early answer is immutable"));
            }
            if let (Some(bound), Some(next)) = (&current.result, &patch.result)
                && canonical_json(&Value::Object(bound.clone())) != canonical_json(&Value::Object(next.clone()))
            {
                return Err(JobError::new("JOB_RESULT_CONFLICT", "A staged or completed job result is immutable"));
            }
            let mut record = patch.merged_into(&current);
            record.revision = current.revision + 1;
            record.updated_at = self.now_iso();
            record.validate()?;
            cancel.check()?;
            self.write(&record)?;
            Ok(record)
        })
    }

    /// Removes expired, finished read-only records across every scope, inspecting at most `limit`
    /// directory entries. Records are otherwise removed only when read again, so results nobody
    /// polls would accumulate without bound.
    pub fn sweep_expired(&self, limit: usize, cancel: &CancelToken) -> JobResult<usize> {
        let mut inspected = 0_usize;
        let mut removed = 0_usize;
        let expired = |record: &Option<JobRecord>| {
            record
                .as_ref()
                .is_some_and(|record| !record.request.mutation && record.status.is_terminal() && job_retention_expired(record, self.clock().now_ms()))
        };
        assert_unlinked(&self.inner.root)?;
        let directories = fs::read_dir(&self.inner.root).map_err(|error| io_error("job storage cannot be listed", &error))?;
        for directory in directories.flatten() {
            inspected += 1;
            if inspected > limit {
                break;
            }
            cancel.check()?;
            let name = directory.file_name().to_string_lossy().into_owned();
            let Ok(file_type) = directory.file_type() else { continue };
            if name == "request-capacity" || file_type.is_symlink() || !file_type.is_dir() || !is_digest(&name) {
                continue;
            }
            let scope_root = contained_generated_path(&self.inner.root, &[&name])?;
            let Ok(entries) = fs::read_dir(&scope_root) else { continue };
            for entry in entries.flatten() {
                inspected += 1;
                if inspected > limit {
                    break;
                }
                let file_name = entry.file_name().to_string_lossy().into_owned();
                let id = file_name.strip_suffix(".json").unwrap_or(&file_name).to_owned();
                let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
                if !is_file || !file_name.ends_with(".json") || !is_job_id(&id) {
                    continue;
                }
                let file = contained_generated_path(&scope_root, &[&file_name])?;
                let read = || self.read_envelope(&file, &id, &name).ok().flatten();
                if !expired(&read()) {
                    continue;
                }
                let deleted = self.locked(cancel, || {
                    if !expired(&read()) {
                        return Ok(false);
                    }
                    match self.unlink(&file, cancel) {
                        Ok(()) => Ok(true),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                        Err(error) => Err(io_error("a job record cannot be removed", &error)),
                    }
                })?;
                if deleted {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// The resources the checkpoints of the unfinished jobs of one workspace keep alive.
    pub fn checkpoint_resources(
        &self,
        workspace_id: &str,
        workspace_identity: &str,
        root_fingerprint: &str,
        cancel: &CancelToken,
    ) -> JobResult<BTreeSet<String>> {
        let mut resources = BTreeSet::new();
        let mut inspected = 0_usize;
        let spend = |inspected: &mut usize, resources: &BTreeSet<String>| -> JobResult<()> {
            cancel.check()?;
            *inspected += 1;
            if *inspected > 100_000 || resources.len() > 100_000 {
                return Err(JobError::new("JOB_RETENTION_LIMIT", "Checkpoint retention enumeration exceeded its fixed work ceiling"));
            }
            Ok(())
        };
        assert_unlinked(&self.inner.root)?;
        let directories = fs::read_dir(&self.inner.root).map_err(|error| io_error("job storage cannot be listed", &error))?;
        for directory in directories.flatten() {
            spend(&mut inspected, &resources)?;
            let name = directory.file_name().to_string_lossy().into_owned();
            if name == "request-capacity" {
                continue;
            }
            let file_type = directory.file_type().map_err(|error| io_error("job storage cannot be listed", &error))?;
            if file_type.is_symlink() || !file_type.is_dir() || !is_digest(&name) {
                return Err(JobError::new("JOB_RECORD_UNSAFE", "Job storage contains an invalid scope entry"));
            }
            let scope_root = contained_generated_path(&self.inner.root, &[&name])?;
            for entry in fs::read_dir(&scope_root).map_err(|error| io_error("a job scope cannot be listed", &error))?.flatten() {
                spend(&mut inspected, &resources)?;
                let file_name = entry.file_name().to_string_lossy().into_owned();
                let kind = entry.file_type().map_err(|error| io_error("a job scope cannot be listed", &error))?;
                if kind.is_file() && file_name.starts_with('.') && file_name.ends_with(".tmp") {
                    continue;
                }
                let id = file_name.strip_suffix(".json").unwrap_or(&file_name).to_owned();
                if !file_name.ends_with(".json") || !kind.is_file() || kind.is_symlink() || !is_job_id(&id) {
                    return Err(JobError::new("JOB_RECORD_UNSAFE", "Job scope contains an invalid record entry"));
                }
                let file = contained_generated_path(&scope_root, &[&file_name])?;
                let Some(record) = self.read_envelope(&file, &id, &name)? else { continue };
                if record.scope.workspace_id != workspace_id
                    || record.scope.workspace_identity != workspace_identity
                    || record.scope.root_fingerprint != root_fingerprint
                    || record.status.is_terminal()
                {
                    continue;
                }
                if let Some(checkpoint) = &record.checkpoint {
                    if let Some(uri) = &checkpoint.resource_uri {
                        resources.insert(uri.clone());
                    }
                    for uri in checkpoint.resources.iter().flatten() {
                        resources.insert(uri.clone());
                    }
                }
            }
        }
        spend(&mut inspected, &resources)?;
        Ok(resources)
    }

    fn record_path(&self, scope: &JobScope, id: &str) -> JobResult<PathBuf> {
        let scope_hash = scope.hash();
        assert_unlinked(&self.inner.root)?;
        assert_unlinked(&self.inner.root.join(&scope_hash))?;
        assert_unlinked(&self.inner.root.join(&scope_hash).join(format!("{id}.json")))?;
        Ok(contained_generated_path(&self.inner.root, &[&scope_hash, &format!("{id}.json")])?)
    }

    fn read(&self, scope: &JobScope, id: &str) -> JobResult<Option<JobRecord>> {
        let file = self.record_path(scope, id)?;
        self.read_envelope(&file, id, &scope.hash())
    }

    fn read_envelope(&self, file: &Path, id: &str, scope_hash: &str) -> JobResult<Option<JobRecord>> {
        let cancel = CancelToken::new();
        // A record being replaced is briefly delete-pending on Windows. The handle is released
        // before parsing, so a slow reader never blocks a concurrent publication.
        let opened = retry_windows_sharing(self.clock().as_ref(), &cancel, self.inner.options.windows, DEFAULT_SHARING_ATTEMPTS, || {
            OpenOptions::new().read(true).open(file)
        });
        let mut handle = match opened {
            Ok(handle) => handle,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error("a job record cannot be opened", &error)),
        };
        let metadata = handle.metadata().map_err(|error| io_error("a job record cannot be inspected", &error))?;
        if !metadata.is_file() || metadata.len() > self.inner.options.max_record_bytes as u64 {
            return Err(JobError::new("JOB_RECORD_INVALID", "Persistent job record exceeds its storage budget or is not a file"));
        }
        let mut text = String::new();
        let read = handle.read_to_string(&mut text);
        drop(handle);
        if let Err(error) = read {
            return if error.kind() == io::ErrorKind::InvalidData {
                Err(JobError::new("JOB_RECORD_INVALID", "Persistent job record is not valid JSON"))
            } else {
                Err(io_error("a job record cannot be read", &error))
            };
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| JobError::new("JOB_RECORD_INVALID", "Persistent job record is not valid JSON"))?;
        let invalid = || JobError::new("JOB_RECORD_INVALID", "Persistent job record authentication or identity is invalid");
        let envelope: Envelope = serde_json::from_value(value).map_err(|_| invalid())?;
        if envelope.record.validate().is_err() || envelope.record.id != id || envelope.record.scope.hash() != scope_hash {
            return Err(invalid());
        }
        let payload = canonical_json(&json!({ "kind": "job-record.v1", "record": envelope.record.to_value() }));
        if !is_digest(&envelope.authentication_tag) || !self.inner.auth.verify_canonical(&payload, &envelope.authentication_tag) {
            return Err(invalid());
        }
        let record = envelope.record;
        if record.request_hash != job_request_hash(&record.scope, &record.request, &record.tool_version) {
            return Err(JobError::new("JOB_RECORD_INVALID", "Persistent job request identity is invalid"));
        }
        Ok(Some(record))
    }

    fn write(&self, record: &JobRecord) -> JobResult<()> {
        self.record_path(&record.scope, &record.id)?;
        let scope_hash = record.scope.hash();
        let directory = contained_generated_path(&self.inner.root, &[&scope_hash])?;
        create_private_directories(&directory).map_err(|error| io_error("the job scope cannot be created", &error))?;
        let target = self.record_path(&record.scope, &record.id)?;
        let temporary = contained_generated_path(&directory, &[&format!(".{}.tmp", secure_id("job"))])?;
        let value = record.to_value();
        let tag = self.inner.auth.authenticate_canonical(&canonical_json(&json!({ "kind": "job-record.v1", "record": value })))?;
        let bytes = canonical_json(&json!({ "record": value, "authenticationTag": tag })).into_bytes();
        if bytes.len() > self.inner.options.max_record_bytes {
            return Err(JobError::new("JOB_RECORD_LIMIT", "Job record exceeds its metadata budget; large inputs and results must use linked resources"));
        }
        let cancel = CancelToken::new();
        let outcome = (|| -> JobResult<()> {
            let file = create_new_private(&temporary, &bytes).map_err(|error| io_error("a job record cannot be written", &error))?;
            file.sync_all().map_err(|error| io_error("a job record cannot be flushed", &error))?;
            drop(file);
            self.record_path(&record.scope, &record.id)?;
            retry_windows_sharing(self.clock().as_ref(), &cancel, self.inner.options.windows, DEFAULT_SHARING_ATTEMPTS, || fs::rename(&temporary, &target))
                .map_err(|error| io_error("a job record cannot be published", &error))?;
            if !cfg!(windows)
                && let Ok(handle) = fs::File::open(&directory)
            {
                let _ = handle.sync_all();
            }
            Ok(())
        })();
        match fs::remove_file(&temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if outcome.is_ok() => return Err(io_error("a temporary job record cannot be removed", &error)),
            Err(_) => {}
        }
        outcome
    }
}
