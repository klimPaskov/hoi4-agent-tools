//! The job service, executor and task helpers over a real store on a fake clock.
//! Cases follow `tests/unit/job-service.test.ts`, `job-executor.test.ts` and
//! `job-transactions.test.ts`.

use std::sync::{Arc, Mutex};

use hoi4_core::canonical::sha256_hex;
use hoi4_jobs::clock::FakeClock;
use hoi4_jobs::executor::{ExecuteOptions, JobExecutor, OperationSet, PreparedWrite};
use hoi4_jobs::record::{Checkpoint, JobFailure, JobRequest, JobScope, JobStatus, JobUpdate};
use hoi4_jobs::scheduler::RequestScheduler;
use hoi4_jobs::service::{JobService, WorkspaceAccess};
use hoi4_jobs::store::{JobStore, JournalAuth, StoreOptions, current_job_owner};
use hoi4_jobs::transactions::{ExecuteHooks, TransactionExecution, TransactionInfo, TransactionPort, TransactionState};
use hoi4_jobs::{CancelToken, JobError, JobResult};
use serde_json::{Map, Value, json};

struct Auth;
impl JournalAuth for Auth {
    fn authenticate_canonical(&self, canonical: &str) -> JobResult<String> {
        Ok(sha256_hex(format!("test-key:{canonical}").as_bytes()))
    }
    fn verify_canonical(&self, canonical: &str, tag: &str) -> bool {
        sha256_hex(format!("test-key:{canonical}").as_bytes()) == tag
    }
}

struct Access {
    write_enabled: bool,
}
impl WorkspaceAccess for Access {
    fn job_scope(&self, workspace_id: &str, principal: Option<&str>) -> JobResult<JobScope> {
        if workspace_id != "ws" {
            return Err(JobError::new("WORKSPACE_INACCESSIBLE", "no such workspace"));
        }
        Ok(JobScope {
            workspace_id: "ws".into(),
            workspace_identity: "a".repeat(64),
            root_fingerprint: "a".repeat(64),
            principal: principal.map(str::to_owned),
        })
    }
    fn write_enabled(&self, _: &str, _: Option<&str>) -> JobResult<bool> {
        Ok(self.write_enabled)
    }
    fn workspace_ids(&self, _: Option<&str>) -> Vec<String> {
        vec!["ws".into()]
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    clock: Arc<FakeClock>,
    jobs: Arc<JobService>,
}

fn fixture(write_enabled: bool) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let clock = FakeClock::new(1_800_000_000_000, 5_000);
    let store = JobStore::open_with(root.path(), Arc::new(Auth), "4.22.3", StoreOptions { clock: clock.clone(), ..StoreOptions::default() }).unwrap();
    Fixture { jobs: Arc::new(JobService::new(store, Arc::new(Access { write_enabled }))), clock, _root: root }
}

fn read_request(key: Option<&str>) -> JobRequest {
    JobRequest { tool_name: "hoi4.event_inspect".into(), arguments: Map::new(), mutation: false, request_key: key.map(str::to_owned), protocol_task: None }
}

fn write_request(key: &str) -> JobRequest {
    JobRequest { tool_name: "hoi4.event_write".into(), arguments: Map::new(), mutation: true, request_key: Some(key.into()), protocol_task: None }
}

fn none() -> CancelToken {
    CancelToken::new()
}

#[test]
fn a_rewrite_needs_an_enabled_write_policy() {
    let fixture = fixture(false);
    let error = fixture.jobs.submit("ws", &write_request("k"), None, &none()).unwrap_err();
    assert_eq!(error.code, "WORKSPACE_WRITE_DISABLED");
    assert!(fixture.jobs.submit("ws", &read_request(None), None, &none()).is_ok());
}

#[test]
fn an_unknown_workspace_gets_no_job() {
    let fixture = fixture(true);
    assert_eq!(fixture.jobs.submit("other", &read_request(None), None, &none()).unwrap_err().code, "WORKSPACE_INACCESSIBLE");
}

#[test]
fn cancelling_a_queued_job_settles_it_at_once() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let cancelled = fixture.jobs.cancel("ws", &job.id, None, &none()).unwrap();
    assert_eq!((cancelled.status, cancelled.cancel_requested), (JobStatus::Cancelled, true));
    // A second cancel returns the same terminal record.
    assert_eq!(fixture.jobs.cancel("ws", &job.id, None, &none()).unwrap().revision, cancelled.revision);
}

#[test]
fn cancelling_a_running_job_only_records_the_request() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    fixture.jobs.store().claim(&fixture.jobs.scope("ws", None).unwrap(), &job.id, &current_job_owner(), &none()).unwrap();
    let cancelled = fixture.jobs.cancel("ws", &job.id, None, &none()).unwrap();
    assert_eq!((cancelled.status, cancelled.cancel_requested), (JobStatus::Running, true));
}

#[test]
fn a_finished_read_result_expires_with_its_retention() {
    let fixture = fixture(true);
    let mut request = read_request(None);
    request.protocol_task = Some(hoi4_jobs::record::ProtocolTask { ttl: Some(60_000), poll_interval: 250 });
    let (job, _) = fixture.jobs.submit("ws", &request, None, &none()).unwrap();
    let scope = fixture.jobs.scope("ws", None).unwrap();
    let owner = current_job_owner();
    fixture.jobs.store().claim(&scope, &job.id, &owner, &none()).unwrap();
    let done = JobUpdate { status: Some(JobStatus::Completed), result: Some(Map::new()), ..JobUpdate::default() };
    fixture.jobs.store().update_owned(&scope, &job.id, &owner.token, &done, &none()).unwrap();
    assert!(fixture.jobs.get("ws", &job.id, None, None).is_ok());
    fixture.clock.advance(61_000);
    assert_eq!(fixture.jobs.get("ws", &job.id, None, None).unwrap_err().code, "JOB_NOT_FOUND");
    // The expired record was removed from disk.
    assert_eq!(fixture.jobs.store().get(&scope, &job.id, None).unwrap_err().code, "JOB_NOT_FOUND");
}

#[test]
fn an_interrupted_queued_job_fails_with_the_given_failure() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let failure = JobFailure::new("JOB_WORKER_EXIT", "the worker stopped");
    let failed = fixture.jobs.fail_interrupted("ws", &job.id, &failure, None, &none()).unwrap();
    assert_eq!(failed.status, JobStatus::Failed);
    assert_eq!(failed.failure.unwrap().code, "JOB_WORKER_EXIT");
}

#[test]
fn an_interrupted_job_with_a_live_owner_is_not_failed() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let scope = fixture.jobs.scope("ws", None).unwrap();
    fixture.jobs.store().claim(&scope, &job.id, &current_job_owner(), &none()).unwrap();
    let error = fixture.jobs.fail_interrupted("ws", &job.id, &JobFailure::new("X", "y"), None, &none()).unwrap_err();
    assert_eq!(error.code, "JOB_OWNER_UNRESOLVED");
}

#[test]
fn an_interrupted_rewrite_with_a_bound_transaction_must_be_reconciled() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &write_request("k"), None, &none()).unwrap();
    let scope = fixture.jobs.scope("ws", None).unwrap();
    let owner = current_job_owner();
    fixture.jobs.store().claim(&scope, &job.id, &owner, &none()).unwrap();
    let bind = JobUpdate {
        transaction: Some(hoi4_jobs::record::TransactionBinding {
            transaction_id: "txn_00000000-0000-4000-8000-000000000001".into(),
            plan_hash: "b".repeat(64),
        }),
        ..JobUpdate::default()
    };
    fixture.jobs.store().update_owned(&scope, &job.id, &owner.token, &bind, &none()).unwrap();
    let error = fixture.jobs.fail_interrupted("ws", &job.id, &JobFailure::new("X", "y"), None, &none()).unwrap_err();
    assert_eq!(error.code, "JOB_RECONCILIATION_REQUIRED");
}

struct NoWrites;
impl TransactionPort for NoWrites {
    fn execute_planned(&self, _: &TransactionInfo, _: Option<&str>, _: &CancelToken, _: &mut ExecuteHooks<'_>) -> JobResult<TransactionExecution> {
        Err(JobError::new("TRANSACTION_UNAVAILABLE", "no writer in this test"))
    }
    fn recover(&self, _: &str, _: &str, _: Option<&str>, _: &CancelToken) -> JobResult<TransactionInfo> {
        Err(JobError::new("TRANSACTION_UNAVAILABLE", "no writer in this test"))
    }
}

fn executor(fixture: &Fixture, operations: OperationSet) -> JobExecutor {
    JobExecutor::new(fixture.jobs.clone(), Arc::new(operations), Some(Arc::new(NoWrites)), RequestScheduler::new(2), None, "4.22.3")
}

#[test]
fn a_read_job_runs_to_a_completed_result() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let mut operations = OperationSet::new();
    operations.register_read("hoi4.event_inspect", |_, context| {
        context.progress(hoi4_jobs::record::Progress { completed: 1.0, total: Some(1.0), message: "done".into() })?;
        let mut result = Map::new();
        result.insert("status".into(), json!("ok"));
        Ok(result)
    });
    let done = executor(&fixture, operations).run("ws", &job.id, None, ExecuteOptions::default()).unwrap();
    assert_eq!(done.status, JobStatus::Completed);
    assert_eq!(done.result.unwrap()["status"], json!("ok"));
    assert_eq!(done.progress.unwrap().message, "done");
}

#[test]
fn an_operation_that_fails_with_a_refusal_keeps_its_public_details() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let mut operations = OperationSet::new();
    operations.register_read("hoi4.event_inspect", |_, _| {
        let mut details = Map::new();
        details.insert("selector".into(), json!("x"));
        Err(JobError::with_details("SELECTOR_UNKNOWN", "no such selector", details))
    });
    let failed = executor(&fixture, operations).run("ws", &job.id, None, ExecuteOptions::default()).unwrap();
    assert_eq!(failed.status, JobStatus::Failed);
    let failure = failed.failure.unwrap();
    assert_eq!(failure.code, "SELECTOR_UNKNOWN");
    assert_eq!(failure.details.unwrap()["selector"], json!("x"));
}

#[test]
fn an_unexpected_io_failure_is_not_published_with_its_message() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let mut operations = OperationSet::new();
    operations.register_read("hoi4.event_inspect", |_, _| Err(JobError::new("JOB_IO_FAILED", "C:\\secret\\path failed")));
    let failed = executor(&fixture, operations).run("ws", &job.id, None, ExecuteOptions::default()).unwrap();
    let failure = failed.failure.unwrap();
    assert_eq!(failure.code, "JOB_EXECUTION_FAILED");
    assert!(!failure.message.contains("secret"));
}

#[test]
fn a_read_past_its_deadline_is_stopped_and_fails() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let clock = fixture.clock.clone();
    let mut operations = OperationSet::new();
    operations.register_read("hoi4.event_inspect", move |_, context| {
        // A long analysis that polls its cancellation: the fake clock moves past the deadline.
        loop {
            context.cancel.check()?;
            clock.advance(1_000);
            std::thread::yield_now();
        }
    });
    let deadline = fixture.clock.now_ms_for_tests() + 5_000;
    let failed = executor(&fixture, operations).run("ws", &job.id, None, ExecuteOptions { deadline_ms: Some(deadline) }).unwrap();
    assert_eq!(failed.status, JobStatus::Failed);
    assert_eq!(failed.failure.unwrap().code, "JOB_DEADLINE_EXCEEDED");
}

#[test]
fn a_cancel_request_stops_a_running_read() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let jobs = fixture.jobs.clone();
    let id = job.id.clone();
    let mut operations = OperationSet::new();
    let cancelled_once = Arc::new(Mutex::new(false));
    operations.register_read("hoi4.event_inspect", move |_, context| {
        loop {
            context.cancel.check()?;
            let mut once = cancelled_once.lock().unwrap();
            if !*once {
                *once = true;
                jobs.cancel("ws", &id, None, &CancelToken::new()).unwrap();
            }
            drop(once);
            std::thread::yield_now();
        }
    });
    let done = executor(&fixture, operations).run("ws", &job.id, None, ExecuteOptions::default()).unwrap();
    assert_eq!(done.status, JobStatus::Cancelled);
}

#[test]
fn a_job_of_another_tool_version_is_not_executed() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let mut operations = OperationSet::new();
    operations.register_read("hoi4.event_inspect", |_, _| Ok(Map::new()));
    let other = JobExecutor::new(fixture.jobs.clone(), Arc::new(operations), None, RequestScheduler::new(1), None, "9.9.9");
    assert_eq!(other.run("ws", &job.id, None, ExecuteOptions::default()).unwrap_err().code, "JOB_VERSION_MISMATCH");
}

#[test]
fn a_staged_result_is_finalized_by_the_replacement_without_rerunning() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    let scope = fixture.jobs.scope("ws", None).unwrap();
    // The first attempt staged its result and its worker died before it completed the job.
    let mut dead = current_job_owner();
    dead.pid = u64::from(dead_pid());
    fixture.jobs.store().claim(&scope, &job.id, &dead, &none()).unwrap();
    let mut result = Map::new();
    result.insert("status".into(), json!("staged"));
    let hash = hoi4_core::canonical::hash_canonical(&Value::Object(result.clone()));
    let staged = JobUpdate {
        result: Some(result),
        checkpoint: Some(Checkpoint {
            source_revision: "c".repeat(64),
            resource_uri: None,
            cursor: "result-ready".into(),
            result_hash: Some(hash),
            state_hash: None,
            resources: None,
        }),
        ..JobUpdate::default()
    };
    fixture.jobs.store().update_owned(&scope, &job.id, &dead.token, &staged, &none()).unwrap();
    let mut operations = OperationSet::new();
    operations.register_read("hoi4.event_inspect", |_, _| panic!("the analysis must not run again"));
    let done = executor(&fixture, operations).run("ws", &job.id, None, ExecuteOptions::default()).unwrap();
    assert_eq!(done.status, JobStatus::Completed);
    assert_eq!(done.result.unwrap()["status"], json!("staged"));
}

#[test]
fn a_preview_rewrite_completes_without_a_transaction() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &write_request("k"), None, &none()).unwrap();
    let mut operations = OperationSet::new();
    operations.register_write(
        "hoi4.event_write",
        |_, _| {
            let mut preview = Map::new();
            preview.insert("preview".into(), json!(true));
            Ok(PreparedWrite::Preview(preview))
        },
        None,
        None,
    );
    let done = executor(&fixture, operations).run("ws", &job.id, None, ExecuteOptions::default()).unwrap();
    assert_eq!(done.status, JobStatus::Completed);
    assert!(done.transaction.is_none());
}

#[test]
fn the_registered_operation_must_match_the_persisted_write_policy() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &write_request("k"), None, &none()).unwrap();
    let mut operations = OperationSet::new();
    operations.register_read("hoi4.event_write", |_, _| Ok(Map::new()));
    assert_eq!(executor(&fixture, operations).run("ws", &job.id, None, ExecuteOptions::default()).unwrap_err().code, "JOB_OPERATION_MISMATCH");
}

#[test]
fn an_unregistered_tool_is_unavailable() {
    let fixture = fixture(true);
    let (job, _) = fixture.jobs.submit("ws", &read_request(None), None, &none()).unwrap();
    assert_eq!(executor(&fixture, OperationSet::new()).run("ws", &job.id, None, ExecuteOptions::default()).unwrap_err().code, "JOB_OPERATION_UNAVAILABLE");
}

#[allow(dead_code)]
fn transaction_info(state: TransactionState) -> TransactionInfo {
    TransactionInfo {
        transaction_id: "tx_1".into(),
        plan_hash: "b".repeat(64),
        workspace_id: "ws".into(),
        principal: None,
        root_fingerprint: "a".repeat(64),
        state,
        rollback_applied: false,
        changed_files: vec![],
        validation_passed: true,
        artifacts: vec![],
        execution_artifacts: vec![],
        failure_text: None,
        failed_check: None,
        blocking_diagnostic: None,
    }
}

fn dead_pid() -> u32 {
    use std::process::{Command, Stdio};
    let mut child = Command::new(std::env::current_exe().unwrap()).arg("--list").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

trait NowForTests {
    fn now_ms_for_tests(&self) -> i64;
}
impl NowForTests for Arc<FakeClock> {
    fn now_ms_for_tests(&self) -> i64 {
        use hoi4_jobs::Clock;
        self.now_ms()
    }
}
