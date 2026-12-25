//! The durable job store: submission, isolation, ownership fencing, tamper detection, recovery
//! after a killed process and stale locks. Waits run on a fake clock with an iteration cap.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use hoi4_core::canonical::sha256_hex;
use hoi4_jobs::clock::FakeClock;
use hoi4_jobs::record::{JobFailure, JobRequest, JobScope, JobStatus, JobUpdate, Progress};
use hoi4_jobs::store::{JobStore, JournalAuth, StoreOptions, current_job_owner};
use hoi4_jobs::{CancelToken, JobResult};
use serde_json::{Map, json};

struct Auth;
impl JournalAuth for Auth {
    fn authenticate_canonical(&self, canonical: &str) -> JobResult<String> {
        Ok(sha256_hex(format!("test-key:{canonical}").as_bytes()))
    }
    fn verify_canonical(&self, canonical: &str, tag: &str) -> bool {
        sha256_hex(format!("test-key:{canonical}").as_bytes()) == tag
    }
}

fn scope(principal: Option<&str>) -> JobScope {
    JobScope { workspace_id: "ws".into(), workspace_identity: "a".repeat(64), root_fingerprint: "a".repeat(64), principal: principal.map(str::to_owned) }
}

fn request(key: Option<&str>, mutation: bool) -> JobRequest {
    let mut arguments = Map::new();
    arguments.insert("selector".into(), json!("all"));
    JobRequest {
        tool_name: if mutation { "hoi4.event_write".into() } else { "hoi4.event_inspect".into() },
        arguments,
        mutation,
        request_key: key.map(str::to_owned),
        protocol_task: None,
    }
}

fn open(root: &Path, clock: Arc<FakeClock>) -> JobStore {
    JobStore::open_with(root, Arc::new(Auth), "4.22.3", StoreOptions { clock, ..StoreOptions::default() }).unwrap()
}

fn none() -> CancelToken {
    CancelToken::new()
}

/// A pid that belonged to a process that has ended.
fn dead_pid() -> u32 {
    let mut child = Command::new(std::env::current_exe().unwrap()).arg("--list").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

fn job_file(root: &Path, scope: &JobScope, id: &str) -> PathBuf {
    let hash = hoi4_core::canonical::hash_canonical(&serde_json::to_value(scope).unwrap());
    root.join("jobs").join(hash).join(format!("{id}.json"))
}

#[test]
fn a_retry_with_the_same_request_key_returns_the_same_job() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let (first, created) = store.submit(&scope(None), &request(Some("k1"), true), &none()).unwrap();
    assert!(created);
    let (second, created_again) = store.submit(&scope(None), &request(Some("k1"), true), &none()).unwrap();
    assert!(!created_again);
    assert_eq!(first.id, second.id);
    assert_eq!(first.status, JobStatus::Queued);
    assert!(first.id.starts_with("job_") && first.id.len() == 68);
}

#[test]
fn a_request_key_bound_to_other_inputs_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    store.submit(&scope(None), &request(Some("k1"), true), &none()).unwrap();
    let mut other = request(Some("k1"), true);
    other.arguments.insert("selector".into(), json!("some"));
    assert_eq!(store.submit(&scope(None), &other, &none()).unwrap_err().code, "JOB_REQUEST_KEY_CONFLICT");
}

#[test]
fn jobs_are_isolated_by_principal() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let (mine, _) = store.submit(&scope(Some("alice")), &request(Some("k"), false), &none()).unwrap();
    assert_eq!(store.get(&scope(Some("bob")), &mine.id, None).unwrap_err().code, "JOB_NOT_FOUND");
    assert_eq!(store.get(&scope(None), &mine.id, None).unwrap_err().code, "JOB_NOT_FOUND");
    assert_eq!(store.get(&scope(Some("alice")), &mine.id, None).unwrap().id, mine.id);
}

#[test]
fn a_tampered_record_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let scope = scope(None);
    let (record, _) = store.submit(&scope, &request(Some("k"), false), &none()).unwrap();
    let file = job_file(root.path(), &scope, &record.id);
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("\"status\":\"queued\"", "\"status\":\"completed\"")).unwrap();
    assert!(store.get(&scope, &record.id, None).is_err());
}

#[test]
fn only_the_claiming_owner_can_update_a_running_job() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let scope = scope(None);
    let (record, _) = store.submit(&scope, &request(Some("k"), false), &none()).unwrap();
    let owner = current_job_owner();
    let (running, recovery) = store.claim(&scope, &record.id, &owner, &none()).unwrap();
    assert_eq!((running.status, recovery), (JobStatus::Running, false));
    let progress = JobUpdate { progress: Some(Progress { completed: 1.0, total: Some(4.0), message: "scanning".into() }), ..JobUpdate::default() };
    assert_eq!(store.update_owned(&scope, &record.id, &owner.token, &progress, &none()).unwrap().progress.unwrap().message, "scanning");
    assert_eq!(store.update_owned(&scope, &record.id, "worker_other", &progress, &none()).unwrap_err().code, "JOB_OWNER_CHANGED");
    let done = JobUpdate { status: Some(JobStatus::Completed), result: Some(Map::new()), ..JobUpdate::default() };
    assert_eq!(store.update_owned(&scope, &record.id, &owner.token, &done, &none()).unwrap().status, JobStatus::Completed);
    // A terminal job moves nowhere.
    let again = JobUpdate { status: Some(JobStatus::Failed), failure: Some(JobFailure::new("X", "y")), ..JobUpdate::default() };
    assert!(store.update_owned(&scope, &record.id, &owner.token, &again, &none()).is_err());
}

#[test]
fn a_live_owner_is_never_replaced() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let scope = scope(None);
    let (record, _) = store.submit(&scope, &request(Some("k"), false), &none()).unwrap();
    store.claim(&scope, &record.id, &current_job_owner(), &none()).unwrap();
    // The first owner is this very process: alive, so a second claim must not take over.
    assert_eq!(store.claim(&scope, &record.id, &current_job_owner(), &none()).unwrap_err().code, "JOB_OWNER_ACTIVE");
}

#[test]
fn a_job_whose_process_was_killed_is_recovered_by_a_replacement() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let scope = scope(None);
    let (record, _) = store.submit(&scope, &request(Some("k"), false), &none()).unwrap();
    // The first execution attempt ran in a process that was then killed.
    let mut killed = current_job_owner();
    killed.pid = u64::from(dead_pid());
    store.claim(&scope, &record.id, &killed, &none()).unwrap();
    let replacement = current_job_owner();
    let (recovered, recovery) = store.claim(&scope, &record.id, &replacement, &none()).unwrap();
    assert!(recovery);
    assert_eq!(recovered.status, JobStatus::Reconciling);
    assert_eq!(recovered.owner.unwrap().token, replacement.token);
    // The killed attempt's token can no longer publish anything.
    let late = JobUpdate { status: Some(JobStatus::Completed), result: Some(Map::new()), ..JobUpdate::default() };
    assert_eq!(store.update_owned(&scope, &record.id, &killed.token, &late, &none()).unwrap_err().code, "JOB_OWNER_CHANGED");
}

#[test]
fn an_owner_on_another_host_is_unresolved_not_dead() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let scope = scope(None);
    let (record, _) = store.submit(&scope, &request(Some("k"), false), &none()).unwrap();
    let mut foreign = current_job_owner();
    foreign.host = "some-other-host".into();
    store.claim(&scope, &record.id, &foreign, &none()).unwrap();
    assert_eq!(store.claim(&scope, &record.id, &current_job_owner(), &none()).unwrap_err().code, "JOB_OWNER_UNRESOLVED");
}

#[test]
fn a_lock_left_by_a_killed_process_does_not_block_the_store() {
    let root = tempfile::tempdir().unwrap();
    let clock = FakeClock::new(1_800_000_000_000, 100);
    let store = open(root.path(), clock.clone());
    store.submit(&scope(None), &request(Some("first"), false), &none()).unwrap();
    // The process that held the store lock was killed: its lease file stays in the slot.
    let host = sha256_hex(hoi4_os::hostname().unwrap_or_default().to_lowercase().as_bytes());
    let slots = root.path().join("jobs").join("request-capacity").join(&host[..16]).join("0");
    std::fs::create_dir_all(&slots).unwrap();
    std::fs::write(slots.join(format!("{}-00000000-0000-4000-8000-000000000000.lease", dead_pid())), b"").unwrap();
    let (record, created) = store.submit(&scope(None), &request(Some("second"), false), &none()).unwrap();
    assert!(created);
    assert_eq!(record.status, JobStatus::Queued);
    assert!(clock.sleeps() < 100, "the wait for the lock was bounded by the fake clock cap");
}

#[test]
fn a_lock_held_by_a_live_process_ends_in_a_busy_error_when_the_wait_runs_out() {
    let root = tempfile::tempdir().unwrap();
    let clock = FakeClock::new(1_800_000_000_000, 100_000);
    let store = open(root.path(), clock.clone());
    store.submit(&scope(None), &request(Some("first"), false), &none()).unwrap();
    // This very process holds the only slot, as a store call that never returns would.
    let host = sha256_hex(hoi4_os::hostname().unwrap_or_default().to_lowercase().as_bytes());
    let slots = root.path().join("jobs").join("request-capacity").join(&host[..16]).join("0");
    std::fs::create_dir_all(&slots).unwrap();
    let lease = slots.join(format!("{}-00000000-0000-4000-8000-000000000001.lease", std::process::id()));
    std::fs::write(&lease, b"").unwrap();
    // As old as the clock of this test, or the store takes it for the lease of a crashed holder.
    let now = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_800_000_000_000);
    std::fs::File::options().write(true).open(&lease).unwrap().set_modified(now).unwrap();
    let error = store.submit(&scope(None), &request(Some("second"), false), &none()).unwrap_err();
    assert_eq!(error.code, "JOB_STORE_BUSY");
}

#[test]
fn listing_pages_in_id_order() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let scope = scope(None);
    let mut ids: Vec<String> = (0..5).map(|index| store.submit(&scope, &request(Some(&format!("k{index}")), false), &none()).unwrap().0.id).collect();
    ids.sort();
    let (page, next) = store.list(&scope, None, Some(2), &none()).unwrap();
    assert_eq!(page.iter().map(|record| record.id.clone()).collect::<Vec<_>>(), ids[..2]);
    let (rest, last) = store.list(&scope, next.as_deref(), Some(10), &none()).unwrap();
    assert_eq!(rest.iter().map(|record| record.id.clone()).collect::<Vec<_>>(), ids[2..]);
    assert!(last.is_none());
}

#[test]
fn failure_details_round_trip_through_the_store() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), FakeClock::new(1_800_000_000_000, 100));
    let scope = scope(None);
    let (record, _) = store.submit(&scope, &request(Some("k"), false), &none()).unwrap();
    let owner = current_job_owner();
    store.claim(&scope, &record.id, &owner, &none()).unwrap();
    let mut details = Map::new();
    details.insert("selector".into(), json!({ "ids": ["a", "b"] }));
    let failure = JobFailure { code: "SELECTOR_UNKNOWN".into(), message: "no such selector".into(), details: Some(details.clone()) };
    let patch = JobUpdate { status: Some(JobStatus::Failed), failure: Some(failure), ..JobUpdate::default() };
    store.update_owned(&scope, &record.id, &owner.token, &patch, &none()).unwrap();
    let read = store.get(&scope, &record.id, None).unwrap();
    assert_eq!(read.failure.unwrap().details, Some(details));
}
