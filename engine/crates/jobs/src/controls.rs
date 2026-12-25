//! The job controls `hoi4.job_inspect` and `hoi4.job_cancel` as engine operations.
//!
//! Adapted from `src/hoi4_agent_tools/core/job-controls.ts` and `src/hoi4_agent_tools/mcp/tools/job.ts`,
//! commit `b55a8aad`. Bounded control traffic never acquires execution capacity or starts a worker.
//!
//! The operations are `tool.job_inspect` and `tool.job_cancel` (ADR 0091, amendment of 2026-12-10).
//! The request is a [`ToolRequest`] plus three top-level fields the server fills in: `principal`,
//! `scopes` (absent means unrestricted) and `serverStateRoot`. The journal key is read from the
//! state folder here and never travels in a request.
//!
//! The answer is `{ "operationResult": <OperationResult> }` for a status, or
//! `{ "toolResult": <stored tool result with the job entry in _meta> }` when `job_inspect` finds a
//! completed job: that stored result is already the MCP-shaped result of the job's own tool.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use serde_json::{Map, Value, json};

use crate::clock::CancelToken;
use crate::error::{JobError, JobResult};
use crate::record::{JobRecord, JobScope, JobStatus, is_job_id};
use crate::service::{JobService, WorkspaceAccess};
use crate::store::{JobStore, open_server_state};

/// The `_meta` key a retained job result carries.
pub const JOB_META_KEY: &str = "io.github.hoopsmc/hoi4-agent-tools/job";

/// The `OperationResult` of a job's status (`statusResult`).
pub fn job_status_result(record: &JobRecord) -> Value {
    let mut data = Map::new();
    data.insert("jobId".into(), json!(record.id));
    data.insert("toolName".into(), json!(record.request.tool_name));
    data.insert("status".into(), json!(record.status.as_str()));
    data.insert("revision".into(), json!(record.revision));
    data.insert("createdAt".into(), json!(record.created_at));
    data.insert("updatedAt".into(), json!(record.updated_at));
    data.insert("cancelRequested".into(), json!(record.cancel_requested));
    data.insert("resultReady".into(), json!(record.result.is_some()));
    if let Some(progress) = &record.progress {
        data.insert("progress".into(), serde_json::to_value(progress).expect("progress serializes"));
    }
    if let Some(failure) = &record.failure {
        data.insert("failure".into(), serde_json::to_value(failure).expect("failure serializes"));
    }
    let mut result = json!({
        "status": "ok",
        "code": if record.status == JobStatus::Failed { "JOB_FAILED" } else { "JOB_STATUS" },
        "workspaceId": record.scope.workspace_id,
        "filesScanned": [],
        "proposedFiles": [],
        "changedFiles": [],
        "diagnostics": [],
        "artifacts": [],
        "validation": { "passed": true, "checks": [] },
        "blockers": [],
        "data": data,
    });
    if record.status == JobStatus::Failed {
        result["status"] = json!("error");
        result["validation"]["passed"] = json!(false);
        if let Some(failure) = &record.failure {
            let mut blocker = json!({ "code": failure.code, "message": failure.message });
            if let Some(details) = &failure.details {
                blocker["details"] = Value::Object(details.clone());
            }
            result["blockers"] = json!([blocker]);
        }
    } else if record.status == JobStatus::Cancelled {
        result["status"] = json!("blocked");
        result["code"] = json!("JOB_CANCELLED");
        result["validation"]["passed"] = json!(false);
    }
    result
}

/// One caller of the controls: who they are and what they may do.
#[derive(Debug, Clone)]
pub struct ControlCaller {
    pub principal: Option<String>,
    /// `None` means no scope restriction.
    pub scopes: Option<Vec<String>>,
}

impl ControlCaller {
    fn require_scope(&self, scope: &str) -> JobResult<()> {
        match &self.scopes {
            Some(scopes) if !scopes.iter().any(|candidate| candidate == scope) => {
                let mut details = Map::new();
                details.insert("requiredScope".into(), json!(scope));
                Err(JobError::with_details("AUTH_SCOPE_REQUIRED", format!("This operation requires the {scope} scope"), details))
            }
            _ => Ok(()),
        }
    }
}

/// The answer of a control call.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlAnswer {
    Status(Value),
    Completed(Value),
}

impl ControlAnswer {
    fn into_value(self) -> Value {
        match self {
            Self::Status(result) => json!({ "operationResult": result }),
            Self::Completed(result) => json!({ "toolResult": result }),
        }
    }
}

/// `JobControlService.call`: inspect or cancel one job of one workspace.
pub fn control_call(
    service: &JobService,
    cancel_tool: bool,
    workspace_id: &str,
    job_id: &str,
    caller: &ControlCaller,
    cancel: &CancelToken,
) -> JobResult<ControlAnswer> {
    if !is_job_id(job_id) {
        return Err(JobError::new("JOB_ID_INVALID", "The job id is malformed"));
    }
    let principal = caller.principal.as_deref();
    let record = service.get(workspace_id, job_id, principal, Some(cancel))?;
    if cancel_tool {
        if record.request.mutation {
            caller.require_scope("hoi4:write")?;
        }
        return Ok(ControlAnswer::Status(job_status_result(&service.cancel(workspace_id, &record.id, principal, cancel)?)));
    }
    if record.status != JobStatus::Completed {
        return Ok(ControlAnswer::Status(job_status_result(&record)));
    }
    let Some(result) = &record.result else {
        return Err(JobError::new("JOB_RESULT_MISSING", "Completed job has no authenticated result"));
    };
    let mut answer = result.clone();
    let mut meta = match answer.remove("_meta") {
        Some(Value::Object(meta)) => meta,
        _ => Map::new(),
    };
    meta.insert(JOB_META_KEY.into(), json!({ "jobId": record.id, "status": record.status.as_str(), "revision": record.revision }));
    answer.insert("_meta".into(), Value::Object(meta));
    Ok(ControlAnswer::Completed(Value::Object(answer)))
}

/// The one workspace a tool call runs in, as the server resolved it.
struct SingleWorkspace {
    workspace: ToolWorkspace,
}

impl WorkspaceAccess for SingleWorkspace {
    fn job_scope(&self, workspace_id: &str, principal: Option<&str>) -> JobResult<JobScope> {
        if workspace_id != self.workspace.id {
            return Err(JobError::new("WORKSPACE_INACCESSIBLE", "The workspace is not available to this call"));
        }
        Ok(JobScope {
            workspace_id: self.workspace.id.clone(),
            workspace_identity: self.workspace.workspace_identity.clone(),
            root_fingerprint: self.workspace.workspace_identity.clone(),
            principal: principal.map(str::to_owned),
        })
    }

    fn write_enabled(&self, _workspace_id: &str, _principal: Option<&str>) -> JobResult<bool> {
        Ok(self.workspace.write_enabled)
    }

    fn workspace_ids(&self, _principal: Option<&str>) -> Vec<String> {
        vec![self.workspace.id.clone()]
    }
}

fn store_cache() -> &'static Mutex<BTreeMap<PathBuf, JobStore>> {
    static CACHE: OnceLock<Mutex<BTreeMap<PathBuf, JobStore>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// The store of one server state folder, opened once per process.
fn store_for(root: &Path) -> JobResult<JobStore> {
    let mut cache = store_cache().lock().expect("job store cache lock");
    if let Some(store) = cache.get(root) {
        return Ok(store.clone());
    }
    let state = open_server_state(root)?;
    let store = JobStore::open(root, Arc::new(state), env!("CARGO_PKG_VERSION"))?;
    cache.insert(root.to_path_buf(), store.clone());
    Ok(store)
}

fn run_tool(request: &Value, cancel_tool: bool) -> JobResult<Value> {
    let tool: ToolRequest = serde_json::from_value(request.clone()).map_err(|_| JobError::new("invalid_request", "the job tool request is malformed"))?;
    let workspace = tool.workspace.ok_or_else(|| JobError::new("invalid_request", "the job tools need a resolved workspace"))?;
    let arguments = tool.arguments.as_object().ok_or_else(|| JobError::new("invalid_request", "the job tool arguments must be an object"))?;
    let job_id = arguments.get("jobId").and_then(Value::as_str).ok_or_else(|| JobError::new("invalid_request", "jobId is required"))?;
    let root = request
        .get("serverStateRoot")
        .and_then(Value::as_str)
        .ok_or_else(|| JobError::new("JOB_STORAGE_UNAVAILABLE", "Persistent jobs require operator-owned server state"))?;
    let caller = ControlCaller {
        principal: request.get("principal").and_then(Value::as_str).map(str::to_owned),
        scopes: request.get("scopes").and_then(Value::as_array).map(|scopes| scopes.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
    };
    let store = store_for(Path::new(root))?;
    let workspace_id = workspace.id.clone();
    let service = JobService::new(store, Arc::new(SingleWorkspace { workspace }));
    let answer = control_call(&service, cancel_tool, &workspace_id, job_id, &caller, &CancelToken::new())?;
    Ok(answer.into_value())
}

fn respond(request: &Value, cancel_tool: bool) -> OpResponse {
    match run_tool(request, cancel_tool) {
        Ok(answer) => OpResponse::ok(answer),
        Err(error) => OpResponse { result: Err(error.to_op_error()), payload: Vec::new() },
    }
}

/// Registers `tool.job_inspect` and `tool.job_cancel`.
pub fn register_controls(registry: &mut Registry) {
    registry.add_fn("tool.job_inspect", |_: &OpContext, request, _| respond(request, false));
    registry.add_fn("tool.job_cancel", |_: &OpContext, request, _| respond(request, true));
}
