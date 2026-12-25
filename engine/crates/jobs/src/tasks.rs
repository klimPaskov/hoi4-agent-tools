//! Protocol-independent task execution, ownership, retention and recovery over durable jobs.
//!
//! Adapted from `src/hoi4_agent_tools/core/operation-tasks.ts`, commit `b55a8aad`. The server
//! (at5-server) validates the tool arguments against its schemas and resolves the workspace
//! before it submits; this module owns what happens to the job afterwards: the task id and its
//! authenticated form, retention, the status and message the protocol shows, a bounded listing,
//! cancellation and the one launcher per job.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use hoi4_core::canonical::{canonical_json, compare_code_units};
use serde_json::{Map, Value, json};

use crate::clock::CancelToken;
use crate::error::{JobError, JobResult};
use crate::record::{JobFailure, JobRecord, JobRequest, JobStatus, ProtocolTask, job_retention_expired};
use crate::service::JobService;
use crate::store::{JournalAuth, OwnerLiveness, current_job_owner, job_owner_liveness};
use crate::worker_host::{JobWorkerHost, WorkerStage, worker_failure};

pub const TASK_POLL_INTERVAL: u64 = 250;
pub const TASK_PAGE_SIZE: usize = 10;
const TASK_RETENTION_DEFAULT_MS: u64 = 24 * 60 * 60 * 1000;
const TASK_RETENTION_MIN_MS: u64 = 60 * 1000;
const TASK_RETENTION_MAX_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// A refusal is read once; it need not outlive a short retry window.
pub const REJECTED_TASK_RETENTION_MS: u64 = 300_000;

/// The task retention for a caller's requested time to live.
pub fn task_retention(ttl_ms: Option<u64>) -> u64 {
    ttl_ms.map_or(TASK_RETENTION_DEFAULT_MS, |ttl| ttl.clamp(TASK_RETENTION_MIN_MS, TASK_RETENTION_MAX_MS))
}

pub fn task_id(record: &JobRecord) -> String {
    format!("{}:{}", record.scope.workspace_id, record.id)
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `<workspace>:job_<64 hex>`, the workspace id being 1 to 64 characters of `[a-z0-9_-]` that
/// start with a letter.
pub fn parse_task_id(value: &str) -> Option<(String, String)> {
    let (workspace, job) = value.split_once(':')?;
    let mut chars = workspace.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    let job_ok = job.strip_prefix("job_").is_some_and(is_hex64);
    (first_ok && rest_ok && workspace.len() <= 64 && job_ok).then(|| (workspace.to_owned(), job.to_owned()))
}

fn task_reference_payload(record: &JobRecord) -> String {
    canonical_json(&json!({ "kind": "operation-task-reference.v1", "scope": record.scope, "id": record.id }))
}

/// What the protocol task answers: a rewrite that published its answer before its after-edit
/// check (ADR 0087) answers with that, and keeps it whatever the check decides later.
pub fn task_result(record: &JobRecord) -> Option<&Map<String, Value>> {
    record.early_result.as_ref().or(if record.status == JobStatus::Completed { record.result.as_ref() } else { None })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Working,
    Completed,
    Cancelled,
    Failed,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

pub fn task_status(record: &JobRecord) -> TaskStatus {
    if record.status == JobStatus::Completed || record.early_result.is_some() {
        TaskStatus::Completed
    } else if record.status == JobStatus::Cancelled {
        TaskStatus::Cancelled
    } else if record.status == JobStatus::Failed {
        TaskStatus::Failed
    } else {
        TaskStatus::Working
    }
}

pub fn task_message(record: &JobRecord) -> Option<String> {
    if let Some(failure) = &record.failure {
        return Some(format!("{}: {}", failure.code, failure.message));
    }
    if let Some(progress) = &record.progress {
        return Some(progress.message.clone());
    }
    record.cancel_requested.then(|| "Cancellation requested".to_owned())
}

/// The final answer of a task; the server shapes the failures into its tool-error envelope.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskOutcome {
    Stored(Map<String, Value>),
    Failed { workspace_id: String, failure: JobFailure },
    Cancelled { workspace_id: String },
}

/// One caller of the task service.
#[derive(Debug, Clone, Default)]
pub struct TaskCaller {
    pub principal: Option<String>,
    /// `None` means no scope restriction.
    pub scopes: Option<Vec<String>>,
}

impl TaskCaller {
    fn require_write(&self) -> JobResult<()> {
        match &self.scopes {
            Some(scopes) if !scopes.iter().any(|scope| scope == "hoi4:write") => {
                let mut details = Map::new();
                details.insert("requiredScope".into(), json!("hoi4:write"));
                Err(JobError::with_details("AUTH_SCOPE_REQUIRED", "This operation requires the hoi4:write scope", details))
            }
            _ => Ok(()),
        }
    }
}

/// Options of one submission.
#[derive(Debug, Clone, Default)]
pub struct SubmitOptions {
    pub ttl_ms: Option<u64>,
    pub rejected: bool,
}

pub struct TaskService {
    jobs: Arc<JobService>,
    host: Arc<JobWorkerHost>,
    auth: Arc<dyn JournalAuth>,
    /// Jobs a launcher thread runs now, so a poll never starts a second one.
    launches: Arc<Mutex<BTreeSet<String>>>,
}

impl TaskService {
    pub fn new(jobs: Arc<JobService>, host: Arc<JobWorkerHost>, auth: Arc<dyn JournalAuth>) -> Self {
        Self { jobs, host, auth, launches: Arc::new(Mutex::new(BTreeSet::new())) }
    }

    /// Submits validated arguments as a protocol task and starts its execution.
    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &self,
        workspace_id: &str,
        tool_name: &str,
        arguments: Map<String, Value>,
        mutation: bool,
        request_key: Option<String>,
        caller: &TaskCaller,
        options: &SubmitOptions,
        cancel: &CancelToken,
    ) -> JobResult<JobRecord> {
        if mutation {
            caller.require_write()?;
        }
        let request = JobRequest {
            tool_name: tool_name.to_owned(),
            arguments,
            mutation,
            request_key,
            protocol_task: Some(ProtocolTask { ttl: Some(task_retention(options.ttl_ms)), poll_interval: TASK_POLL_INTERVAL }),
        };
        let (record, _) = self.jobs.submit(workspace_id, &request, caller.principal.as_deref(), cancel)?;
        self.ensure_execution(&record, caller.principal.as_deref());
        Ok(record)
    }

    /// Stores a refusal as a completed task so an authorization failure keeps the tool-error
    /// envelope (`completeRejectedTask`). `result` is the already shaped error result.
    #[allow(clippy::too_many_arguments)]
    pub fn complete_rejected(
        &self,
        fallback_workspace_id: &str,
        tool_name: &str,
        arguments: Map<String, Value>,
        result: Map<String, Value>,
        caller: &TaskCaller,
        ttl_ms: Option<u64>,
        cancel: &CancelToken,
    ) -> JobResult<JobRecord> {
        let request = JobRequest {
            tool_name: tool_name.to_owned(),
            arguments,
            mutation: false,
            request_key: Some(format!("rejected:{}", crate::fsutil::secure_id("request"))),
            protocol_task: Some(ProtocolTask { ttl: Some(task_retention(ttl_ms).min(REJECTED_TASK_RETENTION_MS)), poll_interval: TASK_POLL_INTERVAL }),
        };
        let principal = caller.principal.as_deref();
        let (record, _) = self.jobs.submit(fallback_workspace_id, &request, principal, cancel)?;
        let owner = current_job_owner();
        let scope = self.jobs.scope(fallback_workspace_id, principal)?;
        self.jobs.store().claim(&scope, &record.id, &owner, cancel)?;
        let patch = crate::record::JobUpdate { status: Some(JobStatus::Completed), result: Some(result), ..Default::default() };
        self.jobs.store().update_owned(&scope, &record.id, &owner.token, &patch, cancel)
    }

    pub fn get(&self, value: &str, caller: &TaskCaller, resume: bool) -> JobResult<Option<JobRecord>> {
        let record = self.find(value, caller)?;
        Ok(self.resume(record, caller, resume))
    }

    /// A durable opaque reference to a task.
    pub fn authenticated_task_id(&self, record: &JobRecord) -> JobResult<String> {
        Ok(format!("{}.{}", task_id(record), self.auth.authenticate_canonical(&task_reference_payload(record))?))
    }

    pub fn get_authenticated(&self, value: &str, caller: &TaskCaller, resume: bool) -> JobResult<Option<JobRecord>> {
        let Some((reference, tag)) = value.rsplit_once('.') else { return Ok(None) };
        if !is_hex64(tag) || parse_task_id(reference).is_none() {
            return Ok(None);
        }
        let Some(record) = self.find(reference, caller)? else { return Ok(None) };
        if !self.auth.verify_canonical(&task_reference_payload(&record), tag) {
            return Ok(None);
        }
        // Verified before resuming: a malformed or guessed reference must not admit execution.
        Ok(self.resume(Some(record), caller, resume))
    }

    fn resume(&self, record: Option<JobRecord>, caller: &TaskCaller, resume: bool) -> Option<JobRecord> {
        let record = record?;
        record.request.protocol_task.as_ref()?;
        if !resume {
            return Some(record);
        }
        // Reading a retained rewrite must not resume it under a credential that lost write scope.
        if record.request.mutation && caller.require_write().is_err() {
            return Some(record);
        }
        self.ensure_execution(&record, caller.principal.as_deref());
        Some(record)
    }

    fn require_task(&self, value: &str, caller: &TaskCaller) -> JobResult<JobRecord> {
        match self.find(value, caller)? {
            Some(record) if record.request.protocol_task.is_some() => Ok(record),
            _ => Err(JobError::new("TASK_NOT_FOUND", "The requested protocol task does not exist")),
        }
    }

    /// Checks that a result the transport shows was published by the job executor.
    pub fn assert_published_result(&self, value: &str, status: TaskStatus, result: &Map<String, Value>, caller: &TaskCaller) -> JobResult<()> {
        let record = self.require_task(value, caller)?;
        let same = task_result(&record).is_some_and(|stored| canonical_json(&Value::Object(stored.clone())) == canonical_json(&Value::Object(result.clone())));
        if status != task_status(&record) || !same {
            return Err(JobError::new("TASK_RESULT_IMMUTABLE", "Protocol task results are published only by the authenticated job executor"));
        }
        Ok(())
    }

    pub fn result(&self, value: &str, caller: &TaskCaller) -> JobResult<TaskOutcome> {
        let mut record = self.require_task(value, caller)?;
        if let Some(early) = &record.early_result {
            return Ok(TaskOutcome::Stored(early.clone()));
        }
        let launching = self.launches.lock().expect("launch lock").contains(value);
        if launching {
            // The launcher publishes the terminal record; wait for it without busy spinning.
            let clock = self.jobs.store().clock().clone();
            let none = CancelToken::new();
            while self.launches.lock().expect("launch lock").contains(value) {
                clock.sleep(TASK_POLL_INTERVAL.min(50), &none);
            }
            record = self.require_task(value, caller)?;
            if let Some(early) = &record.early_result {
                return Ok(TaskOutcome::Stored(early.clone()));
            }
        }
        match (record.status, &record.result, &record.failure) {
            (JobStatus::Completed, Some(result), _) => Ok(TaskOutcome::Stored(result.clone())),
            (JobStatus::Failed, _, failure) => Ok(TaskOutcome::Failed {
                workspace_id: record.scope.workspace_id.clone(),
                failure: failure.clone().unwrap_or_else(|| JobFailure::new("JOB_FAILED", "The background operation failed")),
            }),
            (JobStatus::Cancelled, _, _) => Ok(TaskOutcome::Cancelled { workspace_id: record.scope.workspace_id.clone() }),
            _ => Err(JobError::new("TASK_RESULT_PENDING", "The protocol task has not reached a terminal state")),
        }
    }

    pub fn cancel(&self, value: &str, caller: &TaskCaller, cancel: &CancelToken) -> JobResult<JobRecord> {
        let record = self.require_task(value, caller)?;
        if record.request.mutation {
            caller.require_write()?;
        }
        self.jobs.cancel(&record.scope.workspace_id, &record.id, caller.principal.as_deref(), cancel)
    }

    /// One page of the caller's tasks across the workspaces they may use, in workspace order.
    pub fn list(&self, caller: &TaskCaller, cursor: Option<&str>, cancel: &CancelToken) -> JobResult<(Vec<JobRecord>, Option<String>)> {
        let mut workspaces = self.jobs.workspaces().workspace_ids(caller.principal.as_deref());
        workspaces.sort_by(|a, b| compare_code_units(a, b));
        let after = match cursor {
            None => None,
            Some(cursor) => Some(parse_task_id(cursor).ok_or_else(|| JobError::new("TASK_CURSOR_INVALID", "The task cursor is invalid for this principal"))?),
        };
        if let Some((workspace, _)) = &after
            && !workspaces.contains(workspace)
        {
            return Err(JobError::new("TASK_CURSOR_INVALID", "The task cursor is invalid for this principal"));
        }
        let now = self.jobs.store().clock().now_ms();
        let mut tasks: Vec<JobRecord> = Vec::new();
        'workspaces: for workspace in &workspaces {
            if let Some((after_workspace, _)) = &after
                && compare_code_units(workspace, after_workspace).is_lt()
            {
                continue;
            }
            let mut job_cursor = after.as_ref().filter(|(after_workspace, _)| after_workspace == workspace).map(|(_, job)| job.clone());
            while tasks.len() <= TASK_PAGE_SIZE {
                let limit = 100.min(TASK_PAGE_SIZE + 1 - tasks.len());
                let page = self.jobs.list(workspace, caller.principal.as_deref(), job_cursor.as_deref(), Some(limit), cancel)?;
                for record in page.records {
                    if record.request.protocol_task.is_some() && !job_retention_expired(&record, now) {
                        tasks.push(record);
                    }
                    if tasks.len() > TASK_PAGE_SIZE {
                        break;
                    }
                }
                match page.next {
                    Some(next) if tasks.len() <= TASK_PAGE_SIZE => job_cursor = Some(next),
                    _ => break,
                }
            }
            if tasks.len() > TASK_PAGE_SIZE {
                break 'workspaces;
            }
        }
        let more = tasks.len() > TASK_PAGE_SIZE;
        tasks.truncate(TASK_PAGE_SIZE);
        let next = more.then(|| task_id(tasks.last().expect("a full page has a last task")));
        Ok((tasks, next))
    }

    fn find(&self, value: &str, caller: &TaskCaller) -> JobResult<Option<JobRecord>> {
        let Some((workspace, job)) = parse_task_id(value) else { return Ok(None) };
        match self.jobs.get(&workspace, &job, caller.principal.as_deref(), None) {
            Ok(record) => {
                if job_retention_expired(&record, self.jobs.store().clock().now_ms()) {
                    Ok(None)
                } else {
                    Ok(Some(record))
                }
            }
            Err(error) if matches!(error.code.as_str(), "JOB_NOT_FOUND" | "WORKSPACE_INACCESSIBLE" | "WORKSPACE_NOT_REGISTERED") => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn ensure_execution(&self, record: &JobRecord, principal: Option<&str>) {
        if record.status.is_terminal() {
            return;
        }
        if record.status != JobStatus::Queued && !record.owner.as_ref().is_some_and(|owner| job_owner_liveness(owner) == OwnerLiveness::Dead) {
            return;
        }
        let key = task_id(record);
        {
            // Registered before the thread starts, so a concurrent poll cannot start a second launcher.
            let mut launches = self.launches.lock().expect("launch lock");
            if !launches.insert(key.clone()) {
                return;
            }
        }
        let (host, jobs, launches) = (self.host.clone(), self.jobs.clone(), self.launches.clone());
        let (workspace_id, id, principal) = (record.scope.workspace_id.clone(), record.id.clone(), principal.map(str::to_owned));
        std::thread::spawn(move || {
            if let Err(error) = host.run(&workspace_id, &id, principal.as_deref()) {
                let failure = worker_failure(&error, None, WorkerStage::Admission);
                let _ = jobs.fail_interrupted(&workspace_id, &id, &failure, principal.as_deref(), &CancelToken::new());
            }
            launches.lock().expect("launch lock").remove(&key);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_the_task_retention_to_one_minute_through_seven_days() {
        assert_eq!(task_retention(None), 86_400_000);
        assert_eq!(task_retention(Some(5)), 60_000);
        assert_eq!(task_retention(Some(u64::MAX)), 604_800_000);
        assert_eq!(task_retention(Some(120_000)), 120_000);
    }

    #[test]
    fn parses_only_well_formed_task_ids() {
        let job = format!("job_{}", "ab".repeat(32));
        assert_eq!(parse_task_id(&format!("mod_1:{job}")), Some(("mod_1".to_owned(), job.clone())));
        assert!(parse_task_id(&format!("1mod:{job}")).is_none());
        assert!(parse_task_id(&format!("Mod:{job}")).is_none());
        assert!(parse_task_id("mod:job_short").is_none());
        assert!(parse_task_id(&format!("{}:{job}", "a".repeat(65))).is_none());
        assert!(parse_task_id("nocolon").is_none());
    }
}
