//! Background jobs: the durable store, service, executor, workers, task protocol and the
//! `job_inspect` and `job_cancel` tools (packet at5-jobs, ADR 0089 step 2 and ADR 0091).
//!
//! Ported from `src/hoi4_agent_tools/core/job-*.ts`, `operation-tasks.ts`, `request-scheduler.ts`,
//! `shared-request-capacity.ts`, `worker-exit.ts` and `src/hoi4_agent_tools/mcp/tools/job.ts`,
//! commit `b55a8aad`; each file names its sources in its header and in this crate's
//! `PROVENANCE.md`.
//!
//! The crate is synchronous (the server has no async runtime): waits take a [`clock::Clock`] and
//! a [`clock::CancelToken`], so tests run on a fake clock with an iteration cap and a stuck wait
//! fails fast.
//!
//! - [`record`]: the durable record and its rules. [`store`]: the on-disk store, in the same
//!   format as the TypeScript 4.22 one. [`service`]: the authorization boundary.
//! - [`capacity`]: execution capacity shared across processes. [`scheduler`]: fair admission.
//! - [`controls`]: `tool.job_inspect` and `tool.job_cancel`.

pub mod capacity;
pub mod clock;
pub mod controls;
pub mod domain;
pub mod error;
pub mod executor;
mod fsutil;
pub mod public_text;
pub mod record;
pub mod scheduler;
pub mod service;
pub mod store;
pub mod tasks;
pub mod transactions;
pub mod worker_exit;
pub mod worker_host;

pub use clock::{CancelToken, Clock, FakeClock, SystemClock};
pub use error::{JobError, JobResult};
pub use record::{JobOwner, JobRecord, JobRequest, JobScope, JobStatus, JobUpdate};
pub use service::{JobService, WorkspaceAccess};
pub use store::{JobStore, JournalAuth};

use hoi4_core::ops::Registry;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through:
/// `tool.job_inspect` and `tool.job_cancel`.
pub fn register(registry: &mut Registry) {
    controls::register_controls(registry);
}
