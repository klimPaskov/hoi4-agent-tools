//! The authorization boundary for persistent jobs.
//!
//! Adapted from `src/hoi4_agent_tools/core/job-service.ts`, commit `b55a8aad`. Transport inputs
//! never supply an ownership scope: the server's workspace resolver does, through
//! [`WorkspaceAccess`].

use std::sync::Arc;

use crate::clock::CancelToken;
use crate::error::{JobError, JobResult};
use crate::record::{JobFailure, JobRecord, JobRequest, JobScope, JobStatus, JobUpdate, job_retention_expired};
use crate::store::{JobStore, OwnerLiveness, current_job_owner, job_owner_liveness};

/// What the job service needs to know about workspaces. The server implements it over its
/// workspace resolver, which also checks the caller's grants.
pub trait WorkspaceAccess: Send + Sync {
    /// The scope jobs of this workspace and principal live in; an error when the caller has no access.
    fn job_scope(&self, workspace_id: &str, principal: Option<&str>) -> JobResult<JobScope>;
    /// Whether the workspace accepts rewrites.
    fn write_enabled(&self, workspace_id: &str, principal: Option<&str>) -> JobResult<bool>;
    /// The ids of the workspaces this principal may use, in the order they are listed.
    fn workspace_ids(&self, principal: Option<&str>) -> Vec<String>;
}

/// One page of jobs.
#[derive(Debug, Clone, PartialEq)]
pub struct JobPage {
    pub records: Vec<JobRecord>,
    pub next: Option<String>,
}

pub struct JobService {
    workspaces: Arc<dyn WorkspaceAccess>,
    store: JobStore,
}

impl JobService {
    pub fn new(store: JobStore, workspaces: Arc<dyn WorkspaceAccess>) -> Self {
        Self { workspaces, store }
    }

    pub fn store(&self) -> &JobStore {
        &self.store
    }

    pub fn workspaces(&self) -> &Arc<dyn WorkspaceAccess> {
        &self.workspaces
    }

    pub fn scope(&self, workspace_id: &str, principal: Option<&str>) -> JobResult<JobScope> {
        self.workspaces.job_scope(workspace_id, principal)
    }

    pub fn submit(&self, workspace_id: &str, request: &JobRequest, principal: Option<&str>, cancel: &CancelToken) -> JobResult<(JobRecord, bool)> {
        let scope = self.scope(workspace_id, principal)?;
        if request.mutation && !self.workspaces.write_enabled(workspace_id, principal)? {
            return Err(JobError::new("WORKSPACE_WRITE_DISABLED", "Background rewrites require an enabled workspace write policy"));
        }
        self.store.submit(&scope, request, cancel)
    }

    /// The job, or `JOB_NOT_FOUND` once its retained read result has expired.
    pub fn get(&self, workspace_id: &str, id: &str, principal: Option<&str>, cancel: Option<&CancelToken>) -> JobResult<JobRecord> {
        let scope = self.scope(workspace_id, principal)?;
        let record = self.store.get(&scope, id, cancel)?;
        if job_retention_expired(&record, self.store.clock().now_ms()) && !record.request.mutation {
            self.store.remove_terminal(&scope, id, &cancel.map(Clone::clone).unwrap_or_default())?;
            return Err(JobError::new("JOB_NOT_FOUND", "The retained job result has expired in the authorized scope"));
        }
        Ok(record)
    }

    pub fn list(&self, workspace_id: &str, principal: Option<&str>, after: Option<&str>, limit: Option<usize>, cancel: &CancelToken) -> JobResult<JobPage> {
        let scope = self.scope(workspace_id, principal)?;
        let (page, next) = self.store.list(&scope, after, limit, cancel)?;
        let now = self.store.clock().now_ms();
        let mut records = Vec::new();
        for record in page {
            if !job_retention_expired(&record, now) {
                records.push(record);
                continue;
            }
            if !record.request.mutation {
                self.store.remove_terminal(&scope, &record.id, cancel)?;
            }
        }
        Ok(JobPage { records, next })
    }

    /// Asks a job to stop: a queued job becomes cancelled at once, a running one records the
    /// request and keeps its own outcome.
    pub fn cancel(&self, workspace_id: &str, id: &str, principal: Option<&str>, cancel: &CancelToken) -> JobResult<JobRecord> {
        let scope = self.scope(workspace_id, principal)?;
        loop {
            cancel.check()?;
            let record = self.store.get(&scope, id, Some(cancel))?;
            if record.status.is_terminal() || record.cancel_requested {
                return Ok(record);
            }
            let mut patch = JobUpdate { cancel_requested: Some(true), ..JobUpdate::default() };
            if record.status == JobStatus::Queued {
                patch.status = Some(JobStatus::Cancelled);
            }
            match self.store.update(&scope, id, record.revision, &patch, cancel) {
                Err(error) if error.code == "JOB_REVISION_CONFLICT" => continue,
                other => return other,
            }
        }
    }

    /// Settles a stopped attempt only when no uncertain write outcome can exist.
    pub fn fail_interrupted(&self, workspace_id: &str, id: &str, failure: &JobFailure, principal: Option<&str>, cancel: &CancelToken) -> JobResult<JobRecord> {
        let scope = self.scope(workspace_id, principal)?;
        loop {
            cancel.check()?;
            let current = self.store.get(&scope, id, Some(cancel))?;
            if current.status.is_terminal() {
                return Ok(current);
            }
            if current.request.mutation && current.transaction.is_some() {
                return Err(JobError::new("JOB_RECONCILIATION_REQUIRED", "An interrupted rewrite must be reconciled from its bound transaction journal"));
            }
            if current.status == JobStatus::Queued {
                let patch = JobUpdate { status: Some(JobStatus::Failed), failure: Some(failure.clone()), ..JobUpdate::default() };
                match self.store.update(&scope, id, current.revision, &patch, cancel) {
                    Err(error) if error.code == "JOB_REVISION_CONFLICT" => continue,
                    other => return other,
                }
            }
            if current.owner.as_ref().is_none_or(|owner| job_owner_liveness(owner) != OwnerLiveness::Dead) {
                return Err(JobError::new("JOB_OWNER_UNRESOLVED", "The interrupted execution owner has not been proven stopped"));
            }
            let owner = current_job_owner();
            let claimed = match self.store.claim(&scope, id, &owner, cancel) {
                Ok((record, _)) => record,
                Err(error) if matches!(error.code.as_str(), "JOB_OWNER_ACTIVE" | "JOB_REVISION_CONFLICT") => continue,
                Err(error) => return Err(error),
            };
            if claimed.status == JobStatus::Cancelled {
                return Ok(claimed);
            }
            let patch = if claimed.cancel_requested {
                JobUpdate { status: Some(JobStatus::Cancelled), ..JobUpdate::default() }
            } else {
                JobUpdate { status: Some(JobStatus::Failed), failure: Some(failure.clone()), ..JobUpdate::default() }
            };
            return match self.store.update_owned(&scope, id, &owner.token, &patch, cancel) {
                Err(error) if matches!(error.code.as_str(), "JOB_OWNER_ACTIVE" | "JOB_REVISION_CONFLICT") => continue,
                other => other,
            };
        }
    }
}
