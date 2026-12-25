//! The durable job record, its validation and the rules that read it.
//!
//! Adapted from `src/hoi4_agent_tools/core/job-store.ts` (the zod schemas, `readCheckpointIdentity`,
//! `jobRequestHash`, `transitions`, `jobRetentionExpired`, `jobTaskTiming`), commit `b55a8aad`.
//! The field names and the canonical JSON are the TypeScript ones, so a 4.22 state directory
//! reads, and a record written here reads in the TypeScript server.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use hoi4_core::canonical::{canonical_json, hash_canonical};

use crate::clock::{iso_from_ms, parse_iso};
use crate::error::{JobError, JobResult};
use crate::public_text::{JOB_FAILURE_DETAILS_MAX_BYTES, canonical_byte_length};

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// A lowercase hex SHA-256.
pub fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `job_` and 64 lowercase hex digits.
pub fn is_job_id(text: &str) -> bool {
    text.strip_prefix("job_").is_some_and(is_digest)
}

fn is_uuid_tail(text: &str) -> bool {
    text.len() == 36 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Who may see a job: the workspace, the identity of its roots and the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobScope {
    pub workspace_id: String,
    pub workspace_identity: String,
    pub root_fingerprint: String,
    /// `null` on disk when the call had no principal; the key is always present.
    pub principal: Option<String>,
}

impl JobScope {
    pub fn validate(&self) -> JobResult<()> {
        let valid = !self.workspace_id.is_empty()
            && is_digest(&self.workspace_identity)
            && is_digest(&self.root_fingerprint)
            && self.principal.as_deref().is_none_or(|principal| !principal.is_empty());
        if valid { Ok(()) } else { Err(invalid("The job scope is malformed")) }
    }

    pub fn hash(&self) -> String {
        hash_canonical(&serde_json::to_value(self).expect("a scope serializes"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Queued,
    Running,
    Reconciling,
    Completed,
    Cancelled,
    Failed,
}

impl JobStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }

    /// The statuses a record in this status may move to (`transitions`).
    pub fn may_become(self, next: JobStatus) -> bool {
        use JobStatus::*;
        match self {
            Queued => matches!(next, Queued | Running | Cancelled | Failed),
            Running => matches!(next, Running | Reconciling | Completed | Cancelled | Failed),
            Reconciling => matches!(next, Reconciling | Running | Completed | Cancelled | Failed),
            Completed | Cancelled | Failed => false,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Reconciling => "reconciling",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// The execution attempt that owns a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobOwner {
    pub token: String,
    pub pid: u64,
    pub host: String,
    pub process_started_at: String,
}

impl JobOwner {
    fn validate(&self) -> JobResult<()> {
        let token_ok = self.token.strip_prefix("worker_").is_some_and(is_uuid_tail);
        if token_ok && self.pid > 0 && self.pid <= MAX_SAFE_INTEGER && !self.host.is_empty() && parse_iso(&self.process_started_at).is_some() {
            Ok(())
        } else {
            Err(invalid("The job owner is malformed"))
        }
    }
}

/// How a task asked to be kept and polled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtocolTask {
    /// Milliseconds, or `null` for no limit; the key is always present.
    pub ttl: Option<u64>,
    pub poll_interval: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobRequest {
    pub tool_name: String,
    pub arguments: Map<String, Value>,
    pub mutation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_task: Option<ProtocolTask>,
}

fn tool_name_ok(name: &str) -> bool {
    name.strip_prefix("hoi4.").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
}

impl JobRequest {
    pub fn validate(&self) -> JobResult<()> {
        if !tool_name_ok(&self.tool_name) {
            return Err(invalid("The job tool name is malformed"));
        }
        if let Some(key) = &self.request_key
            && (key.is_empty() || utf16_len(key) > 256)
        {
            return Err(invalid("The request key must hold 1 to 256 characters"));
        }
        if self.mutation && self.request_key.is_none() {
            return Err(invalid("Background rewrites require a reusable request key"));
        }
        if let Some(task) = &self.protocol_task
            && (task.ttl == Some(0) || !(50..=60_000).contains(&task.poll_interval))
        {
            return Err(invalid("The protocol task timing is out of range"));
        }
        Ok(())
    }

    /// The request without the protocol view, which is not part of its identity.
    pub fn execution_value(&self) -> Value {
        let mut value = serde_json::to_value(self).expect("a request serializes");
        if let Some(map) = value.as_object_mut() {
            map.remove("protocolTask");
        }
        value
    }
}

/// The identity of one request under one scope and tool version.
pub fn job_request_hash(scope: &JobScope, request: &JobRequest, tool_version: &str) -> String {
    hash_canonical(&json!({ "scope": scope, "request": request.execution_value(), "toolVersion": tool_version }))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Progress {
    pub completed: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    pub message: String,
}

impl Progress {
    fn validate(&self) -> JobResult<()> {
        if self.completed < 0.0 || self.total.is_some_and(|total| total < 0.0) || utf16_len(&self.message) > 4096 {
            return Err(invalid("The job progress is out of range"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransactionBinding {
    pub transaction_id: String,
    pub plan_hash: String,
}

impl TransactionBinding {
    fn validate(&self) -> JobResult<()> {
        let id_ok = self.transaction_id.strip_prefix("txn_").is_some_and(is_uuid_tail);
        if id_ok && is_digest(&self.plan_hash) { Ok(()) } else { Err(invalid("The transaction binding is malformed")) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Checkpoint {
    pub source_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_uri: Option<String>,
    pub cursor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Vec<String>>,
}

impl Checkpoint {
    fn validate(&self) -> JobResult<()> {
        let ok = is_digest(&self.source_revision)
            && !self.cursor.is_empty()
            && self.resource_uri.as_deref().is_none_or(|uri| !uri.is_empty())
            && self.result_hash.as_deref().is_none_or(is_digest)
            && self.state_hash.as_deref().is_none_or(is_digest)
            && self.resources.as_ref().is_none_or(|list| list.len() <= 257 && list.iter().all(|uri| !uri.is_empty()));
        if ok { Ok(()) } else { Err(invalid("The job checkpoint is malformed")) }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobFailure {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

impl JobFailure {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_owned(), message: message.into(), details: None }
    }

    fn validate(&self) -> JobResult<()> {
        let details_ok =
            self.details.as_ref().is_none_or(|details| canonical_byte_length(&Value::Object(details.clone()), JOB_FAILURE_DETAILS_MAX_BYTES).is_some());
        if !self.code.is_empty() && utf16_len(&self.message) <= 4096 && details_ok {
            Ok(())
        } else {
            Err(invalid("Job failure details exceed the stored size limit"))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskVisibility {
    pub renewed_at: String,
    /// `null` for no expiry; the key is always present.
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobRecord {
    pub version: u32,
    pub id: String,
    pub revision: u64,
    pub scope: JobScope,
    pub request: JobRequest,
    pub request_hash: String,
    pub tool_version: String,
    pub status: JobStatus,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_visibility: Option<TaskVisibility>,
    pub cancel_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<JobOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction: Option<TransactionBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_recipe: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<Checkpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Map<String, Value>>,
    /// A rewrite's answer published once its edit is written, before its check ends (ADR 0087).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub early_result: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<JobFailure>,
}

fn invalid(message: &str) -> JobError {
    JobError::new("JOB_RECORD_INVALID", message)
}

impl JobRecord {
    /// The checks of `recordSchema`: field shapes, then the cross-field rules.
    pub fn validate(&self) -> JobResult<()> {
        if self.version != 1 || !is_job_id(&self.id) || self.revision == 0 || self.revision > MAX_SAFE_INTEGER {
            return Err(invalid("The job identity or revision is malformed"));
        }
        self.scope.validate()?;
        self.request.validate()?;
        if !is_digest(&self.request_hash) {
            return Err(invalid("The job request hash is malformed"));
        }
        let (created, updated) = (parse_iso(&self.created_at), parse_iso(&self.updated_at));
        if created.is_none() || updated.is_none() {
            return Err(invalid("The job timestamps are malformed"));
        }
        if let Some(owner) = &self.owner {
            owner.validate()?;
        }
        if let Some(progress) = &self.progress {
            progress.validate()?;
        }
        if let Some(binding) = &self.transaction {
            binding.validate()?;
        }
        if let Some(checkpoint) = &self.checkpoint {
            checkpoint.validate()?;
        }
        if let Some(failure) = &self.failure {
            failure.validate()?;
        }
        if let Some(visibility) = &self.task_visibility {
            let renewed = parse_iso(&visibility.renewed_at);
            let expires = visibility.expires_at.as_deref().map(parse_iso);
            if renewed.is_none() || expires == Some(None) {
                return Err(invalid("The task visibility is malformed"));
            }
        }
        // Cross-field rules (`superRefine`).
        if self.status == JobStatus::Completed && self.result.is_none() {
            return Err(invalid("Completed jobs require a recorded result"));
        }
        if self.status == JobStatus::Failed && self.failure.is_none() {
            return Err(invalid("Failed jobs require recorded failure evidence"));
        }
        if self.early_result.is_some() && (!self.request.mutation || self.transaction.is_none()) {
            return Err(invalid("An early answer requires a bound mutation transaction"));
        }
        if self.transaction.is_some() && !self.request.mutation {
            return Err(invalid("Read-only jobs cannot bind write transactions"));
        }
        if self.write_recipe.is_some() && (!self.request.mutation || self.transaction.is_none()) {
            return Err(invalid("A write result recipe requires a bound mutation transaction"));
        }
        if let Some(progress) = &self.progress
            && progress.total.is_some_and(|total| progress.completed > total)
        {
            return Err(invalid("Completed progress exceeds total work"));
        }
        if let Some(visibility) = &self.task_visibility {
            let renewed = parse_iso(&visibility.renewed_at).unwrap_or(0);
            let expires = visibility.expires_at.as_deref().and_then(parse_iso);
            let bad = !self.request.mutation
                || self.request.protocol_task.is_none()
                || !self.status.is_terminal()
                || renewed < updated.unwrap_or(0)
                || expires.is_some_and(|expires| expires <= renewed);
            if bad {
                return Err(invalid("Renewed task visibility requires a terminal mutation receipt and a valid lifetime"));
            }
        }
        if let Some(result) = &self.result
            && self.status != JobStatus::Completed
        {
            let result_hash = hash_canonical(&Value::Object(result.clone()));
            let staged = !self.request.mutation
                && self
                    .checkpoint
                    .as_ref()
                    .is_some_and(|checkpoint| checkpoint.cursor == "result-ready" && checkpoint.result_hash.as_deref() == Some(result_hash.as_str()));
            if !staged {
                return Err(invalid("A staged read result requires an authenticated result-ready checkpoint"));
            }
        }
        Ok(())
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("a record serializes")
    }

    pub fn canonical(&self) -> String {
        canonical_json(&self.to_value())
    }

    pub fn created_ms(&self) -> i64 {
        parse_iso(&self.created_at).unwrap_or(0)
    }

    pub fn updated_ms(&self) -> i64 {
        parse_iso(&self.updated_at).unwrap_or(0)
    }
}

/// The fields a worker or a controller may change on a record (`JobUpdate`). A field left `None`
/// is not part of the patch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobUpdate {
    pub status: Option<JobStatus>,
    pub cancel_requested: Option<bool>,
    pub progress: Option<Progress>,
    pub transaction: Option<TransactionBinding>,
    pub write_recipe: Option<Map<String, Value>>,
    pub checkpoint: Option<Checkpoint>,
    pub result: Option<Map<String, Value>>,
    pub early_result: Option<Map<String, Value>>,
    pub failure: Option<JobFailure>,
}

impl JobUpdate {
    pub fn status(status: JobStatus) -> Self {
        Self { status: Some(status), ..Self::default() }
    }

    /// The patch merged over a record, as `{ ...current, ...patch }`.
    pub fn merged_into(&self, record: &JobRecord) -> JobRecord {
        let mut merged = record.clone();
        if let Some(status) = self.status {
            merged.status = status;
        }
        if let Some(flag) = self.cancel_requested {
            merged.cancel_requested = flag;
        }
        if let Some(value) = &self.progress {
            merged.progress = Some(value.clone());
        }
        if let Some(value) = &self.transaction {
            merged.transaction = Some(value.clone());
        }
        if let Some(value) = &self.write_recipe {
            merged.write_recipe = Some(value.clone());
        }
        if let Some(value) = &self.checkpoint {
            merged.checkpoint = Some(value.clone());
        }
        if let Some(value) = &self.result {
            merged.result = Some(value.clone());
        }
        if let Some(value) = &self.early_result {
            merged.early_result = Some(value.clone());
        }
        if let Some(value) = &self.failure {
            merged.failure = Some(value.clone());
        }
        merged
    }
}

/// Only authenticated read-result and frontier commitments authorize automatic worker recovery.
pub fn read_checkpoint_identity(record: &JobRecord) -> Option<String> {
    if record.request.mutation || record.cancel_requested || record.status.is_terminal() {
        return None;
    }
    let checkpoint = record.checkpoint.as_ref()?;
    if checkpoint.cursor == "result-ready"
        && let Some(result) = &record.result
        && checkpoint.result_hash.as_deref() == Some(hash_canonical(&Value::Object(result.clone())).as_str())
    {
        return Some(format!("result:{}", checkpoint.result_hash.as_deref().unwrap_or_default()));
    }
    let frontier = checkpoint.cursor.strip_prefix("analysis:").is_some_and(is_digest);
    if frontier && let (Some(state_hash), Some(_)) = (&checkpoint.state_hash, &checkpoint.resource_uri) {
        return Some(format!("{}:{}:{}", checkpoint.cursor, checkpoint.source_revision, state_hash));
    }
    None
}

/// Whether a retained record has outlived its protocol retention (`jobRetentionExpired`).
pub fn job_retention_expired(record: &JobRecord, now_ms: i64) -> bool {
    if let Some(visibility) = &record.task_visibility {
        return visibility.expires_at.as_deref().and_then(parse_iso).is_some_and(|expires| expires <= now_ms);
    }
    match record.request.protocol_task.as_ref().and_then(|task| task.ttl) {
        Some(ttl) => record.status.is_terminal() && record.updated_ms().saturating_add(ttl as i64) <= now_ms,
        None => false,
    }
}

/// The wire timing of a task, distinct from the execution timestamps after an exact retry.
pub fn job_task_timing(record: &JobRecord) -> (String, Option<i64>) {
    let ttl = record.request.protocol_task.as_ref().and_then(|task| task.ttl);
    let completed_lifetime = if record.status.is_terminal() { (record.updated_ms() - record.created_ms()).max(0) } else { 0 };
    let last_updated = record.task_visibility.as_ref().map_or_else(|| record.updated_at.clone(), |visibility| visibility.renewed_at.clone());
    let ttl_ms = match &record.task_visibility {
        None => ttl.map(|ttl| ttl as i64 + completed_lifetime),
        Some(visibility) => visibility.expires_at.as_deref().and_then(parse_iso).map(|expires| expires - record.created_ms()),
    };
    (last_updated, ttl_ms)
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: i64) -> String {
    iso_from_ms(ms)
}
