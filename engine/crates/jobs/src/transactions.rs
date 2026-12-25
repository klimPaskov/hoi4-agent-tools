//! One write boundary for background execution and interrupted-outcome reconciliation.
//!
//! Adapted from `src/hoi4_agent_tools/core/job-transactions.ts`, commit `b55a8aad`. The rewrite
//! engine itself is reached through [`TransactionPort`], which the writer packets implement over
//! `hoi4-txn`: this file owns the job rules (bind the journal before the apply, never replay a
//! write whose outcome is uncertain, reconcile from the journal) and nothing of the write itself.

use serde_json::{Map, Value, json};

use crate::clock::CancelToken;
use crate::error::{JobError, JobResult};
use crate::record::{JobFailure, JobRecord, JobStatus, JobUpdate, TransactionBinding};
use crate::service::JobService;

pub type JobOutput = Map<String, Value>;

/// The state of a transaction in its journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionState {
    Planned,
    Applied,
    RolledBack,
    Failed,
    /// Any other state: no stable outcome.
    Other,
}

/// What a job needs to know about a transaction manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct TransactionInfo {
    pub transaction_id: String,
    pub plan_hash: String,
    pub workspace_id: String,
    pub principal: Option<String>,
    pub root_fingerprint: String,
    pub state: TransactionState,
    /// Whether the rollback of a failed transaction was applied.
    pub rollback_applied: bool,
    /// Workspace-relative paths of the files the transaction writes.
    pub changed_files: Vec<String>,
    pub validation_passed: bool,
    pub artifacts: Vec<Value>,
    pub execution_artifacts: Vec<Value>,
    /// `code: message` of the failure the journal recorded.
    pub failure_text: Option<String>,
    /// The message of the first validation check that failed.
    pub failed_check: Option<String>,
    /// `CODE: message at path:line` of the first blocking diagnostic.
    pub blocking_diagnostic: Option<String>,
}

/// The result of applying a planned transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct TransactionExecution {
    pub transaction: TransactionInfo,
    /// `applied` or the other outcome the rewrite engine reported.
    pub outcome: String,
    pub artifacts: Vec<Value>,
}

/// A callback of an apply, told which transaction it is about.
pub type TransactionHook<'a> = &'a mut dyn FnMut(&TransactionInfo) -> JobResult<()>;

/// Callbacks of one apply.
pub struct ExecuteHooks<'a> {
    /// Runs once the transaction is planned and before any source is touched.
    pub before_apply: TransactionHook<'a>,
    /// Runs once the edit is durably written, before the after-edit check ends.
    pub after_write: Option<TransactionHook<'a>>,
    /// How long to wait for another rewrite that holds the workspace lock.
    pub lock_wait_ms: Option<u64>,
}

/// The rewrite engine as the job code sees it.
pub trait TransactionPort: Send + Sync {
    /// Applies a planned transaction (`executePlannedTransaction`).
    fn execute_planned(
        &self,
        transaction: &TransactionInfo,
        principal: Option<&str>,
        cancel: &CancelToken,
        hooks: &mut ExecuteHooks<'_>,
    ) -> JobResult<TransactionExecution>;
    /// The stable state of a transaction after recovery (`recoverTransaction`).
    fn recover(&self, workspace_id: &str, transaction_id: &str, principal: Option<&str>, cancel: &CancelToken) -> JobResult<TransactionInfo>;
}

pub type JobWriteCompletion<'a> = &'a dyn Fn(&TransactionExecution, bool, Option<&JobOutput>) -> JobResult<JobOutput>;

/// An answer published once a rewrite's edit is written, before its check ends (ADR 0087).
pub struct EarlyAnswer<'a> {
    pub lock_wait_ms: u64,
    pub answer: &'a dyn Fn(&TransactionExecution, Option<&JobOutput>) -> JobResult<JobOutput>,
}

/// The default result of a rewrite job.
pub fn default_write_result(execution: &TransactionExecution, reconciled: bool) -> JobOutput {
    let artifacts: Vec<Value> =
        execution.artifacts.iter().chain(&execution.transaction.execution_artifacts).chain(&execution.transaction.artifacts).cloned().collect();
    let changed: Vec<Value> =
        if execution.outcome == "applied" { execution.transaction.changed_files.iter().map(|path| json!(path)).collect() } else { Vec::new() };
    let mut result = Map::new();
    result.insert("execution".into(), json!(execution.outcome));
    result.insert("reconciled".into(), json!(reconciled));
    result.insert("validationPassed".into(), json!(execution.transaction.validation_passed));
    result.insert("artifacts".into(), Value::Array(artifacts));
    result.insert("changedFiles".into(), Value::Array(changed));
    result
}

fn default_completion(execution: &TransactionExecution, reconciled: bool, _recipe: Option<&JobOutput>) -> JobResult<JobOutput> {
    Ok(default_write_result(execution, reconciled))
}

/// The size figures of a scan limit error, so the message names the file and the limit.
fn scan_limit_text(details: &Map<String, Value>) -> String {
    let mb = |value: Option<&Value>| value.and_then(Value::as_f64).map_or("?".to_owned(), |bytes| format!("{:.1} MiB", bytes / 1_048_576.0));
    let mut parts: Vec<String> = Vec::new();
    if let Some(file) = details.get("file").and_then(Value::as_str) {
        let size = details.get("fileBytes").map_or(String::new(), |bytes| format!(" ({})", mb(Some(bytes))));
        parts.push(format!("file {file}{size}"));
    }
    if details.contains_key("bytes") && details.contains_key("limit") {
        parts.push(format!("{} read of the {} scan limit", mb(details.get("bytes")), mb(details.get("limit"))));
    }
    if let Some(limit) = details.get("perFileLimit") {
        parts.push(format!("per-file limit {}", mb(Some(limit))));
    }
    if let (Some(files), Some(limit)) = (details.get("files").and_then(Value::as_f64), details.get("limit").and_then(Value::as_f64))
        && !details.contains_key("bytes")
    {
        parts.push(format!("{files} files against the limit of {limit}"));
    }
    if parts.is_empty() { String::new() } else { format!(" [{}]", parts.join("; ")) }
}

/// Why the write stopped: the blocking diagnostic first (the part an agent can act on), the first
/// failed check, then the error's code and message, in at most 700 characters.
pub fn failure_cause(error: Option<&JobError>, transaction: &TransactionInfo) -> String {
    let cause = match error {
        Some(error) => {
            let inner = error.details.get("cause").and_then(Value::as_object);
            match inner.and_then(|inner| inner.get("code")).and_then(Value::as_str) {
                None => format!("{}: {}", error.code, error.message),
                Some(code) => {
                    let message = inner.and_then(|inner| inner.get("message")).and_then(Value::as_str).unwrap_or(&error.message);
                    let scan = if code.starts_with("SCAN_") {
                        inner.and_then(|inner| inner.get("details")).and_then(Value::as_object).map(scan_limit_text).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    format!("{code}: {message}{scan}")
                }
            }
        }
        None => transaction.failure_text.clone().unwrap_or_default(),
    };
    let text: Vec<String> = [transaction.blocking_diagnostic.clone().unwrap_or_default(), transaction.failed_check.clone().unwrap_or_default(), cause]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    if text.is_empty() {
        return String::new();
    }
    let joined = format!(" ({})", text.join("; "));
    joined.chars().take(700).collect()
}

/// The shared write boundary of a job.
pub struct JobTransactions<'a> {
    port: &'a dyn TransactionPort,
    jobs: &'a JobService,
}

impl<'a> JobTransactions<'a> {
    pub fn new(port: &'a dyn TransactionPort, jobs: &'a JobService) -> Self {
        Self { port, jobs }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute(
        &self,
        workspace_id: &str,
        id: &str,
        owner_token: &str,
        transaction: &TransactionInfo,
        principal: Option<&str>,
        cancel: &CancelToken,
        recipe: Option<&JobOutput>,
        completion: Option<JobWriteCompletion<'_>>,
        early: Option<&EarlyAnswer<'_>>,
    ) -> JobResult<JobRecord> {
        let completion = completion.unwrap_or(&default_completion);
        let job = self.owned(workspace_id, id, owner_token, principal, cancel)?;
        Self::assert_transaction(&job, transaction)?;
        if let Some(bound) = &job.transaction {
            if bound.transaction_id != transaction.transaction_id || bound.plan_hash != transaction.plan_hash {
                return Err(JobError::new("JOB_TRANSACTION_CONFLICT", "The retry does not match the job transaction binding"));
            }
            return self.reconcile(workspace_id, id, owner_token, principal, cancel, true, Some(completion));
        }
        self.apply(&job, owner_token, transaction, principal, cancel, recipe, completion, early)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reconcile(
        &self,
        workspace_id: &str,
        id: &str,
        owner_token: &str,
        principal: Option<&str>,
        cancel: &CancelToken,
        resume_planned: bool,
        completion: Option<JobWriteCompletion<'_>>,
    ) -> JobResult<JobRecord> {
        let completion = completion.unwrap_or(&default_completion);
        let job = self.owned(workspace_id, id, owner_token, principal, cancel)?;
        let Some(binding) = &job.transaction else {
            return Err(JobError::new("JOB_TRANSACTION_UNBOUND", "No persisted transaction binding exists for this job"));
        };
        let transaction = self.port.recover(workspace_id, &binding.transaction_id, principal, cancel)?;
        Self::assert_transaction(&job, &transaction)?;
        if transaction.plan_hash != binding.plan_hash {
            return Err(JobError::new("JOB_TRANSACTION_CONFLICT", "The recorded transaction plan does not match the job binding"));
        }
        match transaction.state {
            TransactionState::Applied => {
                let execution = TransactionExecution { transaction, outcome: "applied".into(), artifacts: Vec::new() };
                self.complete(&job, owner_token, &execution, true, principal, job.write_recipe.as_ref(), completion)
            }
            TransactionState::Planned => {
                if resume_planned {
                    return self.apply(&job, owner_token, &transaction, principal, cancel, job.write_recipe.as_ref(), completion, None);
                }
                if job.cancel_requested {
                    let patch = JobUpdate { status: Some(JobStatus::Cancelled), cancel_requested: Some(true), ..JobUpdate::default() };
                    return self.update_owned(&job, owner_token, principal, &patch);
                }
                self.fail(
                    &job,
                    owner_token,
                    "JOB_REWRITE_NOT_APPLIED",
                    "Execution stopped before source application; the plan was not replayed".into(),
                    principal,
                )
            }
            TransactionState::RolledBack | TransactionState::Failed => {
                let restored = transaction.rollback_applied;
                let message = if restored {
                    format!("The interrupted rewrite was restored; it was not replayed{}", failure_cause(None, &transaction))
                } else {
                    "The transaction could not establish a completed or restored outcome".to_owned()
                };
                self.fail(&job, owner_token, if restored { "JOB_REWRITE_RESTORED" } else { "JOB_REWRITE_RECOVERY_REQUIRED" }, message, principal)
            }
            TransactionState::Other => Err(JobError::new("JOB_TRANSACTION_UNRESOLVED", "The transaction has no stable outcome after recovery")),
        }
    }

    fn update_owned(&self, job: &JobRecord, owner_token: &str, principal: Option<&str>, patch: &JobUpdate) -> JobResult<JobRecord> {
        let scope = self.jobs.scope(&job.scope.workspace_id, principal)?;
        self.jobs.store().update_owned(&scope, &job.id, owner_token, patch, &CancelToken::new())
    }

    fn owned(&self, workspace_id: &str, id: &str, owner_token: &str, principal: Option<&str>, cancel: &CancelToken) -> JobResult<JobRecord> {
        let job = self.jobs.get(workspace_id, id, principal, Some(cancel))?;
        if job.owner.as_ref().map(|owner| owner.token.as_str()) != Some(owner_token) {
            return Err(JobError::new("JOB_OWNER_CHANGED", "The job is owned by another execution attempt"));
        }
        if !job.request.mutation || !matches!(job.status, JobStatus::Running | JobStatus::Reconciling) {
            return Err(JobError::new("JOB_STATE_CONFLICT", "An active rewrite job is required"));
        }
        Ok(job)
    }

    fn assert_transaction(job: &JobRecord, transaction: &TransactionInfo) -> JobResult<()> {
        if transaction.workspace_id != job.scope.workspace_id
            || transaction.principal != job.scope.principal
            || transaction.root_fingerprint != job.scope.root_fingerprint
        {
            return Err(JobError::new("JOB_TRANSACTION_SCOPE_MISMATCH", "The transaction does not belong to the authorized job scope"));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(
        &self,
        job: &JobRecord,
        owner_token: &str,
        transaction: &TransactionInfo,
        principal: Option<&str>,
        cancel: &CancelToken,
        recipe: Option<&JobOutput>,
        completion: JobWriteCompletion<'_>,
        early: Option<&EarlyAnswer<'_>>,
    ) -> JobResult<JobRecord> {
        let scope = self.jobs.scope(&job.scope.workspace_id, principal)?;
        let store = self.jobs.store();
        let mut before_apply = |planned: &TransactionInfo| -> JobResult<()> {
            let patch = JobUpdate {
                transaction: Some(TransactionBinding { transaction_id: planned.transaction_id.clone(), plan_hash: planned.plan_hash.clone() }),
                write_recipe: recipe.cloned(),
                ..JobUpdate::default()
            };
            let bound = store.update_owned(&scope, &job.id, owner_token, &patch, cancel)?;
            if bound.cancel_requested {
                return Err(JobError::aborted("Job cancellation was requested before application"));
            }
            Ok(())
        };
        let mut after_write = |written: &TransactionInfo| -> JobResult<()> {
            let Some(early) = early else { return Ok(()) };
            // The edit is durable: publish the answer, then let the check run as before.
            let execution = TransactionExecution { transaction: written.clone(), outcome: "applied".into(), artifacts: Vec::new() };
            let answer = (early.answer)(&execution, recipe)?;
            let patch = JobUpdate { early_result: Some(answer), ..JobUpdate::default() };
            store.update_owned(&scope, &job.id, owner_token, &patch, cancel)?;
            Ok(())
        };
        let mut hooks = ExecuteHooks {
            before_apply: &mut before_apply,
            after_write: if early.is_some() { Some(&mut after_write) } else { None },
            lock_wait_ms: early.map(|early| early.lock_wait_ms),
        };
        let executed = self.port.execute_planned(transaction, principal, cancel, &mut hooks);
        let outcome = match executed {
            Ok(execution) => return self.complete(job, owner_token, &execution, false, principal, recipe, completion),
            Err(error) => error,
        };
        // Publication of the job result can fail after the source commit. Consult the journal;
        // never replay the write merely because the caller did not receive its result.
        let current = self.jobs.get(&job.scope.workspace_id, &job.id, principal, None)?;
        if current.status == JobStatus::Completed {
            return Ok(current);
        }
        if current.owner.as_ref().map(|owner| owner.token.as_str()) != Some(owner_token) {
            return Err(JobError::new("JOB_OWNER_CHANGED", "The job is owned by another execution attempt"));
        }
        if let Some(binding) = &current.transaction {
            let recovered = self.port.recover(&job.scope.workspace_id, &binding.transaction_id, principal, &CancelToken::new())?;
            Self::assert_transaction(&current, &recovered)?;
            match recovered.state {
                TransactionState::Applied => {
                    let execution = TransactionExecution { transaction: recovered, outcome: "applied".into(), artifacts: Vec::new() };
                    return self.complete(&current, owner_token, &execution, true, principal, current.write_recipe.as_ref().or(recipe), completion);
                }
                TransactionState::RolledBack => {
                    let message = format!("The rewrite failed and its original source was restored{}", failure_cause(Some(&outcome), &recovered));
                    return self.fail(&current, owner_token, "JOB_REWRITE_RESTORED", message, principal);
                }
                TransactionState::Failed => {
                    return self.fail(
                        &current,
                        owner_token,
                        "JOB_REWRITE_RECOVERY_REQUIRED",
                        "The transaction could not establish a completed or restored outcome".into(),
                        principal,
                    );
                }
                _ => {}
            }
        }
        if outcome.is_abort() {
            let patch = JobUpdate { status: Some(JobStatus::Cancelled), cancel_requested: Some(true), ..JobUpdate::default() };
            return self.update_owned(job, owner_token, principal, &patch);
        }
        let (code, message) = if outcome.code.is_empty() || outcome.code == "JOB_IO_FAILED" {
            ("JOB_REWRITE_FAILED".to_owned(), "The rewrite failed before a committed outcome could be recorded".to_owned())
        } else {
            (outcome.code.clone(), outcome.message.clone())
        };
        self.fail(&current, owner_token, &code, message, principal)
    }

    #[allow(clippy::too_many_arguments)]
    fn complete(
        &self,
        job: &JobRecord,
        owner_token: &str,
        execution: &TransactionExecution,
        reconciled: bool,
        principal: Option<&str>,
        recipe: Option<&JobOutput>,
        completion: JobWriteCompletion<'_>,
    ) -> JobResult<JobRecord> {
        let result = completion(execution, reconciled, recipe)?;
        let patch = JobUpdate { status: Some(JobStatus::Completed), result: Some(result), ..JobUpdate::default() };
        self.update_owned(job, owner_token, principal, &patch)
    }

    fn fail(&self, job: &JobRecord, owner_token: &str, code: &str, message: String, principal: Option<&str>) -> JobResult<JobRecord> {
        let patch = JobUpdate { status: Some(JobStatus::Failed), failure: Some(JobFailure::new(code, message)), ..JobUpdate::default() };
        self.update_owned(job, owner_token, principal, &patch)
    }
}
