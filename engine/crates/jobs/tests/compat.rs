//! A state directory written by the TypeScript 4.22 server is read by the Rust store: the same
//! file layout, record authentication, job ids and request hashes. The fixture was written by
//! `JobStore` of `src/hoi4_agent_tools/core/job-store.ts` with a synthetic journal key.

use std::path::Path;
use std::sync::Arc;

use hoi4_jobs::CancelToken;
use hoi4_jobs::record::{JobRequest, JobScope, JobStatus};
use hoi4_jobs::store::{JobStore, open_server_state};
use serde_json::{Map, Value, json};

/// The modes the server gives its state: a checkout and a temporary folder have others.
fn make_private(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    make_private(to, 0o700);
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
            make_private(&target, 0o600);
        }
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    store: JobStore,
    scope: JobScope,
    ids: Value,
}

fn fixture() -> Fixture {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ts-4.22");
    let root = tempfile::tempdir().unwrap();
    copy_dir(&source, root.path());
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(root.path().join("ids.json")).unwrap()).unwrap();
    let scope: JobScope = serde_json::from_value(meta["scope"].clone()).unwrap();
    let tool_version = meta["toolVersion"].as_str().unwrap().to_owned();
    let state = open_server_state(root.path()).unwrap();
    let store = JobStore::open(root.path(), Arc::new(state), &tool_version).unwrap();
    Fixture { store, scope, ids: meta["ids"].clone(), _root: root }
}

fn id(fixture: &Fixture, name: &str) -> String {
    fixture.ids[name].as_str().unwrap().to_owned()
}

#[test]
fn reads_every_record_the_typescript_store_wrote() {
    let fixture = fixture();
    let queued = fixture.store.get(&fixture.scope, &id(&fixture, "queued"), None).unwrap();
    assert_eq!((queued.status, queued.revision, queued.request.tool_name.as_str()), (JobStatus::Queued, 1, "hoi4.event_inspect"));
    let completed = fixture.store.get(&fixture.scope, &id(&fixture, "completed"), None).unwrap();
    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(completed.progress.unwrap().message, "scanning events");
    assert_eq!(completed.result.unwrap()["structuredContent"], json!({ "status": "ok" }));
    let failed = fixture.store.get(&fixture.scope, &id(&fixture, "failed"), None).unwrap();
    let failure = failed.failure.unwrap();
    assert_eq!((failure.code.as_str(), failure.details), ("SELECTOR_UNKNOWN", Some(json!({ "ids": ["a", "b"] }).as_object().unwrap().clone())));
    let running = fixture.store.get(&fixture.scope, &id(&fixture, "running"), None).unwrap();
    assert_eq!(running.status, JobStatus::Running);
    assert_eq!(running.owner.unwrap().host, "fixture-host");
    assert!(running.request.mutation);
}

#[test]
fn lists_the_four_jobs_of_the_scope() {
    let fixture = fixture();
    let (records, next) = fixture.store.list(&fixture.scope, None, None, &CancelToken::new()).unwrap();
    assert_eq!(records.len(), 4);
    assert!(next.is_none());
}

#[test]
fn a_retry_with_the_stored_request_key_finds_the_typescript_job() {
    // The job id is an HMAC of the scope and key under the journal key: finding the same job
    // proves the id derivation, the request hash and the tool version string are byte-compatible.
    let fixture = fixture();
    let mut arguments = Map::new();
    arguments.insert("relativePath".into(), json!("events/a.txt"));
    let request =
        JobRequest { tool_name: "hoi4.event_write".into(), arguments, mutation: true, request_key: Some("fixture-write-1".into()), protocol_task: None };
    let (record, created) = fixture.store.submit(&fixture.scope, &request, &CancelToken::new()).unwrap();
    assert!(!created, "the Rust store derived a different job id than the TypeScript one");
    assert_eq!(record.id, id(&fixture, "running"));
}

#[test]
fn another_principal_cannot_read_the_fixture() {
    let fixture = fixture();
    let mut other = fixture.scope.clone();
    other.principal = Some("bob".into());
    assert_eq!(fixture.store.get(&other, &id(&fixture, "queued"), None).unwrap_err().code, "JOB_NOT_FOUND");
}

#[test]
fn a_record_written_by_rust_is_readable_with_the_same_key_and_layout() {
    let fixture = fixture();
    let mut arguments = Map::new();
    arguments.insert("selector".into(), json!("rust"));
    let request = JobRequest { tool_name: "hoi4.event_inspect".into(), arguments, mutation: false, request_key: None, protocol_task: None };
    let (record, _) = fixture.store.submit(&fixture.scope, &request, &CancelToken::new()).unwrap();
    let again = fixture.store.get(&fixture.scope, &record.id, None).unwrap();
    assert_eq!(again, record);
}
