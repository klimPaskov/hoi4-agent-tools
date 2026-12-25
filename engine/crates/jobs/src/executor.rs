//! Durable execution of one job: claim, run the typed operation, record the outcome.
//!
//! Adapted from `src/hoi4_agent_tools/core/job-executor.ts` and
//! `src/hoi4_agent_tools/core/job-operation-registration.ts`, commit `b55a8aad`. The operations a
//! worker runs are typed functions registered by the domain crates (never a command string, a
//! module name or a transport request). CPU and process isolation is the worker host's job.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use hoi4_core::canonical::hash_canonical;
use serde_json::{Map, Value, json};

use crate::capacity::SharedRequestCapacity;
use crate::clock::{CancelToken, Clock};
use crate::domain::is_domain_tool;
use crate::error::{JobError, JobResult};
use crate::public_text::job_failure_from_error;
use crate::record::{Checkpoint, JobFailure, JobRecord, JobStatus, JobUpdate, Progress};
use crate::scheduler::RequestScheduler;
use crate::service::JobService;
use crate::store::{OwnerLiveness, current_job_owner, job_owner_liveness};
use crate::transactions::{EarlyAnswer, JobOutput, JobTransactions, TransactionInfo, TransactionPort, default_write_result};

/// How long an edit that answers before its check waits for the previous edit's check.
pub const EARLY_ANSWER_LOCK_WAIT_MS: u64 = 30_000;
const WATCH_INTERVAL_MS: u64 = 250;

/// The hooks an operation uses to report progress and keep checkpoints, fenced by the job owner.
pub struct JobExecutionContext {
    pub workspace_id: String,
    pub principal: Option<String>,
    pub cancel: CancelToken,
    pub checkpoint: Option<Checkpoint>,
    jobs: Arc<JobService>,
    owner_token: String,
    job_id: String,
    last_progress: Arc<Mutex<Option<String>>>,
}

/// The checkpoint fields a staged result adds to; the cursor and the result hash are set here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedCheckpoint {
    pub source_revision: String,
    pub resource_uri: Option<String>,
    pub state_hash: Option<String>,
    pub resources: Option<Vec<String>>,
}

impl JobExecutionContext {
    fn update(&self, patch: &JobUpdate) -> JobResult<()> {
        let scope = self.jobs.scope(&self.workspace_id, self.principal.as_deref())?;
        self.jobs.store().update_owned(&scope, &self.job_id, &self.owner_token, patch, &self.cancel).map(drop)
    }

    pub fn progress(&self, progress: Progress) -> JobResult<()> {
        *self.last_progress.lock().expect("progress lock") = Some(progress.message.clone());
        self.update(&JobUpdate { progress: Some(progress), ..JobUpdate::default() })
    }

    pub fn save_checkpoint(&self, checkpoint: Checkpoint) -> JobResult<()> {
        self.update(&JobUpdate { checkpoint: Some(checkpoint), ..JobUpdate::default() })
    }

    /// Stores a finished read result with the checkpoint that commits to its bytes, so a
    /// replacement worker finalizes it without rerunning the analysis.
    pub fn stage_result(&self, result: JobOutput, staged: StagedCheckpoint) -> JobResult<()> {
        let result_hash = hash_canonical(&Value::Object(result.clone()));
        let checkpoint = Checkpoint {
            source_revision: staged.source_revision,
            resource_uri: staged.resource_uri,
            cursor: "result-ready".into(),
            result_hash: Some(result_hash),
            state_hash: staged.state_hash,
            resources: staged.resources,
        };
        self.update(&JobUpdate { result: Some(result), checkpoint: Some(checkpoint), ..JobUpdate::default() })
    }
}

/// What a rewrite prepared: a transaction to apply, or a validated artifact-only preview.
pub enum PreparedWrite {
    Write { transaction: Box<TransactionInfo>, recipe: Option<JobOutput> },
    Preview(JobOutput),
}

type ReadFn = dyn Fn(&Map<String, Value>, &JobExecutionContext) -> JobResult<JobOutput> + Send + Sync;
type PrepareFn = dyn Fn(&Map<String, Value>, &JobExecutionContext) -> JobResult<PreparedWrite> + Send + Sync;
type CompleteFn = dyn Fn(&Map<String, Value>, &crate::transactions::TransactionExecution, bool, Option<&JobOutput>, &JobExecutionContext) -> JobResult<JobOutput>
    + Send
    + Sync;
type EarlyFn = dyn Fn(&Map<String, Value>) -> bool + Send + Sync;

/// One typed core operation.
pub enum Operation {
    Read(Box<ReadFn>),
    Write { prepare: Box<PrepareFn>, complete: Option<Box<CompleteFn>>, answers_before_check: Option<Box<EarlyFn>> },
}

impl Operation {
    pub fn is_mutation(&self) -> bool {
        matches!(self, Self::Write { .. })
    }
}

/// The typed operations of one worker, by tool name.
#[derive(Default)]
pub struct OperationSet {
    operations: BTreeMap<String, Operation>,
}

impl OperationSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_read(&mut self, name: &str, run: impl Fn(&Map<String, Value>, &JobExecutionContext) -> JobResult<JobOutput> + Send + Sync + 'static) {
        self.add(name, Operation::Read(Box::new(run)));
    }

    pub fn register_write(
        &mut self,
        name: &str,
        prepare: impl Fn(&Map<String, Value>, &JobExecutionContext) -> JobResult<PreparedWrite> + Send + Sync + 'static,
        complete: Option<Box<CompleteFn>>,
        answers_before_check: Option<Box<EarlyFn>>,
    ) {
        self.add(name, Operation::Write { prepare: Box::new(prepare), complete, answers_before_check });
    }

    fn add(&mut self, name: &str, operation: Operation) {
        assert!(!self.operations.contains_key(name), "Duplicate job operation: {name}");
        self.operations.insert(name.to_owned(), operation);
    }

    pub fn get(&self, name: &str) -> JobResult<&Operation> {
        self.operations.get(name).ok_or_else(|| JobError::new("JOB_OPERATION_UNAVAILABLE", "No typed core operation is registered for this job"))
    }
}

/// The checks `registerWorkerOperations` makes before a domain's operations are loaded: the tool
/// must be a known domain tool, and a matching prefix never authorizes an unknown suffix.
pub fn require_domain_tool(tool_name: &str) -> JobResult<()> {
    if is_domain_tool(tool_name) { Ok(()) } else { Err(JobError::new("JOB_OPERATION_UNAVAILABLE", "No trusted worker domain matches this job")) }
}

/// Options of one run.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecuteOptions {
    /// Epoch milliseconds; a read-only operation still running then is stopped and the job fails
    /// with `JOB_DEADLINE_EXCEEDED`.
    pub deadline_ms: Option<i64>,
}

static NEXT_ADMISSION_OWNER: AtomicU64 = AtomicU64::new(1);

/// Durable execution coordination.
pub struct JobExecutor {
    jobs: Arc<JobService>,
    operations: Arc<OperationSet>,
    transactions: Option<Arc<dyn TransactionPort>>,
    scheduler: RequestScheduler,
    capacity: Option<Arc<SharedRequestCapacity>>,
    admission_owner: u64,
    tool_version: String,
}

fn is_service_error(error: &JobError) -> bool {
    !error.is_abort() && error.code != "JOB_IO_FAILED"
}

impl JobExecutor {
    pub fn new(
        jobs: Arc<JobService>,
        operations: Arc<OperationSet>,
        transactions: Option<Arc<dyn TransactionPort>>,
        scheduler: RequestScheduler,
        capacity: Option<Arc<SharedRequestCapacity>>,
        tool_version: &str,
    ) -> Self {
        Self {
            jobs,
            operations,
            transactions,
            scheduler,
            capacity,
            admission_owner: NEXT_ADMISSION_OWNER.fetch_add(1, Ordering::SeqCst),
            tool_version: tool_version.to_owned(),
        }
    }

    pub fn run(&self, workspace_id: &str, id: &str, principal: Option<&str>, options: ExecuteOptions) -> JobResult<JobRecord> {
        let none = CancelToken::new();
        let initial = self.jobs.get(workspace_id, id, principal, None)?;
        if initial.status.is_terminal() {
            return Ok(initial);
        }
        let operation = self.operations.get(&initial.request.tool_name)?;
        if operation.is_mutation() != initial.request.mutation {
            return Err(JobError::new("JOB_OPERATION_MISMATCH", "The registered operation does not match the persisted write policy"));
        }
        if initial.tool_version != self.tool_version {
            return Err(JobError::new("JOB_VERSION_MISMATCH", "This job requires its recorded tool version for execution"));
        }
        let scope = self.jobs.scope(workspace_id, principal)?;
        let owner = current_job_owner();
        let claimed = match self.jobs.store().claim(&scope, id, &owner, &none) {
            Ok((record, _)) => record,
            Err(error) if matches!(error.code.as_str(), "JOB_OWNER_ACTIVE" | "JOB_TERMINAL") => return self.jobs.get(workspace_id, id, principal, None),
            Err(error) => return Err(error),
        };
        if claimed.status == JobStatus::Cancelled {
            return Ok(claimed);
        }
        if !operation.is_mutation()
            && let (Some(result), Some(checkpoint)) = (&claimed.result, &claimed.checkpoint)
            && checkpoint.cursor == "result-ready"
            && checkpoint.result_hash.as_deref() == Some(hash_canonical(&Value::Object(result.clone())).as_str())
        {
            let patch = JobUpdate { status: Some(JobStatus::Completed), result: Some(result.clone()), ..JobUpdate::default() };
            return self.jobs.store().update_owned(&scope, id, &owner.token, &patch, &none);
        }
        let controller = CancelToken::new();
        let watch_stop = CancelToken::new();
        let watch_failure: Arc<Mutex<Option<JobError>>> = Arc::new(Mutex::new(None));
        let last_progress: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(claimed.progress.as_ref().map(|progress| progress.message.clone())));
        let clock = self.jobs.store().clock().clone();
        let context = JobExecutionContext {
            workspace_id: workspace_id.to_owned(),
            principal: principal.map(str::to_owned),
            cancel: controller.clone(),
            checkpoint: claimed.checkpoint.clone(),
            jobs: self.jobs.clone(),
            owner_token: owner.token.clone(),
            last_progress: last_progress.clone(),
            job_id: id.to_owned(),
        };
        std::thread::scope(|threads| {
            let watcher = threads.spawn(|| {
                self.watch(
                    workspace_id,
                    id,
                    principal,
                    &owner.token,
                    &controller,
                    &watch_stop,
                    &watch_failure,
                    &last_progress,
                    options.deadline_ms,
                    operation.is_mutation(),
                    clock.as_ref(),
                );
            });
            let outcome = self.execute(operation, &initial, &claimed, &owner.token, &context, &controller);
            let result = match outcome {
                Ok(record) => Ok(record),
                Err(error) => self.settle_failure(operation, &initial, &owner.token, &context, &watch_failure, error),
            };
            watch_stop.cancel();
            let _ = watcher.join();
            result
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn watch(
        &self,
        workspace_id: &str,
        id: &str,
        principal: Option<&str>,
        owner_token: &str,
        controller: &CancelToken,
        stop: &CancelToken,
        failure: &Arc<Mutex<Option<JobError>>>,
        last_progress: &Arc<Mutex<Option<String>>>,
        deadline_ms: Option<i64>,
        mutation: bool,
        clock: &dyn Clock,
    ) {
        let deadline = if mutation { None } else { deadline_ms };
        while !stop.is_cancelled() {
            if let Some(deadline) = deadline
                && clock.now_ms() >= deadline
            {
                let message = {
                    let progress = last_progress.lock().expect("progress lock");
                    let during = progress.as_ref().map_or(String::new(), |text| format!(" during: {}", text.chars().take(160).collect::<String>()));
                    format!("The job ran past its deadline and was stopped{during}; narrow its selector or limits, or raise jobDeadlineSeconds")
                };
                let error = JobError::new("JOB_DEADLINE_EXCEEDED", message);
                *failure.lock().expect("failure lock") = Some(error.clone());
                controller.cancel_with(error);
                return;
            }
            match self.jobs.get(workspace_id, id, principal, None) {
                Ok(current) => {
                    if current.cancel_requested {
                        controller.cancel_with(JobError::aborted("Job cancelled"));
                        return;
                    }
                    if current.owner.as_ref().map(|owner| owner.token.as_str()) != Some(owner_token) {
                        let error = JobError::new("JOB_OWNER_CHANGED", "The execution attempt lost ownership");
                        *failure.lock().expect("failure lock") = Some(error.clone());
                        controller.cancel_with(error);
                        return;
                    }
                }
                Err(error) => {
                    if stop.is_cancelled() {
                        return;
                    }
                    *failure.lock().expect("failure lock") = Some(error.clone());
                    controller.cancel_with(error);
                    return;
                }
            }
            let wait = deadline.map_or(WATCH_INTERVAL_MS, |deadline| ((deadline - clock.now_ms()).max(1) as u64).min(WATCH_INTERVAL_MS));
            clock.sleep(wait, stop);
        }
    }

    fn execute(
        &self,
        operation: &Operation,
        initial: &JobRecord,
        claimed: &JobRecord,
        owner_token: &str,
        context: &JobExecutionContext,
        controller: &CancelToken,
    ) -> JobResult<JobRecord> {
        let workspace_id = context.workspace_id.as_str();
        let principal = context.principal.as_deref();
        let id = initial.id.as_str();
        let bytes = serde_json::to_string(&initial.request).map_or(0, |text| text.len());
        let admitted = |lease_action: &dyn Fn() -> JobResult<JobRecord>| -> JobResult<JobRecord> {
            match &self.capacity {
                Some(capacity) => capacity.run(controller, |_lease| lease_action()),
                None => lease_action(),
            }
        };
        self.scheduler.run(self.admission_owner, bytes, controller, || {
            admitted(&|| match operation {
                Operation::Write { prepare, complete, answers_before_check } => {
                    let port = self.transaction_port()?;
                    let writes = JobTransactions::new(port, &self.jobs);
                    let arguments = &initial.request.arguments;
                    let completion =
                        |execution: &crate::transactions::TransactionExecution, reconciled: bool, recipe: Option<&JobOutput>| -> JobResult<JobOutput> {
                            match complete {
                                Some(complete) => complete(arguments, execution, reconciled, recipe, context),
                                None => Ok(default_write_result(execution, reconciled)),
                            }
                        };
                    if claimed.transaction.is_some() {
                        return writes.reconcile(workspace_id, id, owner_token, principal, controller, true, Some(&completion));
                    }
                    match prepare(arguments, context)? {
                        PreparedWrite::Preview(preview) => {
                            controller.check()?;
                            let patch = JobUpdate { status: Some(JobStatus::Completed), result: Some(preview), ..JobUpdate::default() };
                            let scope = self.jobs.scope(workspace_id, principal)?;
                            self.jobs.store().update_owned(&scope, id, owner_token, &patch, controller)
                        }
                        PreparedWrite::Write { transaction, recipe } => {
                            let early_answer = |execution: &crate::transactions::TransactionExecution, recipe: Option<&JobOutput>| -> JobResult<JobOutput> {
                                let answer = completion(execution, false, recipe)?;
                                Ok(with_after_edit_check(answer, workspace_id, id))
                            };
                            let early = answers_before_check
                                .as_ref()
                                .is_some_and(|answers| answers(arguments))
                                .then_some(EarlyAnswer { lock_wait_ms: EARLY_ANSWER_LOCK_WAIT_MS, answer: &early_answer });
                            writes.execute(
                                workspace_id,
                                id,
                                owner_token,
                                &transaction,
                                principal,
                                controller,
                                recipe.as_ref(),
                                Some(&completion),
                                early.as_ref(),
                            )
                        }
                    }
                }
                Operation::Read(run) => {
                    let result = run(&initial.request.arguments, context)?;
                    controller.check()?;
                    let patch = JobUpdate { status: Some(JobStatus::Completed), result: Some(result), ..JobUpdate::default() };
                    let scope = self.jobs.scope(workspace_id, principal)?;
                    self.jobs.store().update_owned(&scope, id, owner_token, &patch, controller)
                }
            })
        })
    }

    fn transaction_port(&self) -> JobResult<&dyn TransactionPort> {
        self.transactions.as_deref().ok_or_else(|| JobError::new("JOB_OPERATION_UNAVAILABLE", "No rewrite engine is attached to this worker"))
    }

    fn settle_failure(
        &self,
        operation: &Operation,
        initial: &JobRecord,
        owner_token: &str,
        context: &JobExecutionContext,
        watch_failure: &Arc<Mutex<Option<JobError>>>,
        error: JobError,
    ) -> JobResult<JobRecord> {
        let workspace_id = context.workspace_id.as_str();
        let principal = context.principal.as_deref();
        let id = initial.id.as_str();
        let current = self.jobs.get(workspace_id, id, principal, None)?;
        if current.status.is_terminal() {
            return Ok(current);
        }
        if current.owner.as_ref().map(|owner| owner.token.as_str()) != Some(owner_token) {
            return Err(error);
        }
        let scope = self.jobs.scope(workspace_id, principal)?;
        let fresh = CancelToken::new();
        let watch = watch_failure.lock().expect("failure lock").clone();
        if operation.is_mutation() && current.transaction.is_some() {
            let port = self.transaction_port()?;
            let writes = JobTransactions::new(port, &self.jobs);
            let completion = |execution: &crate::transactions::TransactionExecution, reconciled: bool, recipe: Option<&JobOutput>| -> JobResult<JobOutput> {
                match operation {
                    Operation::Write { complete: Some(complete), .. } => complete(&initial.request.arguments, execution, reconciled, recipe, context),
                    _ => Ok(default_write_result(execution, reconciled)),
                }
            };
            return writes.reconcile(workspace_id, id, owner_token, principal, &fresh, false, Some(&completion));
        }
        if current.cancel_requested && watch.is_none() {
            let patch = JobUpdate { status: Some(JobStatus::Cancelled), cancel_requested: Some(true), ..JobUpdate::default() };
            return self.jobs.store().update_owned(&scope, id, owner_token, &patch, &fresh);
        }
        let cause = watch.unwrap_or(error);
        // A refusal keeps its bounded public details so every answer can return them (#327).
        let failure = if is_service_error(&cause) {
            job_failure_from_error(&cause)
        } else {
            JobFailure::new("JOB_EXECUTION_FAILED", "The typed operation failed; no completed result was recorded")
        };
        let patch = JobUpdate { status: Some(JobStatus::Failed), failure: Some(failure), ..JobUpdate::default() };
        self.jobs.store().update_owned(&scope, id, owner_token, &patch, &fresh)
    }

    /// Whether the previous owner of a job is proven dead (used by hosts before a recovery run).
    pub fn owner_is_dead(record: &JobRecord) -> bool {
        record.owner.as_ref().is_some_and(|owner| job_owner_liveness(owner) == OwnerLiveness::Dead)
    }
}

/// The answer a rewrite gives before its after-edit check ends: its normal tool result for an
/// applied edit, with `structuredContent.data.afterEditCheck` naming the job whose final result
/// is the check's outcome. A result without structured data is returned unchanged.
pub fn with_after_edit_check(mut result: JobOutput, workspace_id: &str, job_id: &str) -> JobOutput {
    let Some(Value::Object(structured)) = result.get_mut("structuredContent") else { return result };
    let Some(Value::Object(data)) = structured.get_mut("data") else { return result };
    data.insert("afterEditCheck".into(), json!({ "status": "running", "workspaceId": workspace_id, "jobId": job_id }));
    result
}
