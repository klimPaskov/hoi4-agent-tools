# Provenance: hoi4-jobs

Sources this crate adapts, one row per adapted file. All sources are from this repository at commit `b55a8aad`.

| Rust file                | Adapted from                                                                                                                                                                              | Commit     |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `src/lib.rs`             | new: module overview and `register` (ADR 0091)                                                                                                                                            | —          |
| `src/error.rs`           | `src/hoi4_agent_tools/core/result.ts` (`ServiceError`) and the `AbortError` of `AbortSignal`                                                                                              | `b55a8aad` |
| `src/clock.rs`           | new: the injected clock, the fake clock with a sleep cap and the cancellation token (the Rust form of `AbortSignal` and `setTimeout`); `z.iso.datetime` of the record schemas              | —          |
| `src/fsutil.rs`          | `src/hoi4_agent_tools/core/windows-sharing.ts`; `src/hoi4_agent_tools/core/canonical.ts` (`secureId`); `assertUnlinked` and the private-directory helpers of `job-store.ts`                | `b55a8aad` |
| `src/public_text.rs`     | `src/hoi4_agent_tools/core/operation-result.ts` (`publicDetailText`, `publicServiceErrorDetails`); `job-store.ts` (`jobFailureFromError`, `boundedJobFailureDetails`)                      | `b55a8aad` |
| `src/record.rs`          | `src/hoi4_agent_tools/core/job-store.ts` (the record, request, owner, checkpoint and failure schemas, `jobRequestHash`, `readCheckpointIdentity`, `jobRetentionExpired`)                    | `b55a8aad` |
| `src/capacity.rs`        | `src/hoi4_agent_tools/core/shared-request-capacity.ts`                                                                                                                                     | `b55a8aad` |
| `src/store.rs`           | `src/hoi4_agent_tools/core/job-store.ts` (`JobStore`, `currentJobOwner`, `jobOwnerLiveness`); `server-state.ts` (the journal key file)                                                     | `b55a8aad` |
| `src/service.rs`         | `src/hoi4_agent_tools/core/job-service.ts`                                                                                                                                                 | `b55a8aad` |
| `src/controls.rs`        | `src/hoi4_agent_tools/core/job-controls.ts`; `src/hoi4_agent_tools/mcp/tools/job.ts`                                                                                                       | `b55a8aad` |
| `src/scheduler.rs`       | `src/hoi4_agent_tools/core/request-scheduler.ts`                                                                                                                                           | `b55a8aad` |
| `src/worker_exit.rs`     | `src/hoi4_agent_tools/core/worker-exit.ts`                                                                                                                                                 | `b55a8aad` |
| `src/domain.rs`          | `src/hoi4_agent_tools/core/domain-tools.ts` (`DOMAIN_TOOL_NAMES`, `MUTATION_TOOL_NAMES`)                                                                                                   | `b55a8aad` |
| `src/transactions.rs`    | `src/hoi4_agent_tools/core/job-transactions.ts`                                                                                                                                            | `b55a8aad` |
| `src/executor.rs`        | `src/hoi4_agent_tools/core/job-executor.ts`; `job-operation-registration.ts`; `analysis-checkpoints.ts` (the checkpoint hooks)                                                             | `b55a8aad` |
| `src/worker_host.rs`     | `src/hoi4_agent_tools/core/job-worker-host.ts`; `job-worker.ts`                                                                                                                            | `b55a8aad` |
| `src/tasks.rs`           | `src/hoi4_agent_tools/core/operation-tasks.ts` (the task service; argument schemas and workspace resolution stay with the server)                                                          | `b55a8aad` |
| `tests/store.rs`         | `tests/unit/job-store.test.ts` (each test names the case it carries)                                                                                                                       | `b55a8aad` |

## Differences from the TypeScript engine

- **Synchronous.** The server has no async runtime, so waits take a `Clock` and a `CancelToken` instead of `await` and an `AbortSignal`. Tests run on a fake clock that panics after a cap of sleeps, so a wait that never ends fails fast.
- **The journal key stays on disk.** `tool.job_inspect` and `tool.job_cancel` take `principal`, `scopes` and `serverStateRoot` as top-level request fields and read the key from `<serverStateRoot>/journal-hmac.key`. The key never crosses the wire.
- **Workers speak JSON lines.** A Node worker used the IPC channel of `child_process`. A Rust worker is any process that runs `worker_main` on its standard input and output. The wire messages carry the same four types (`ready`, job, `accepted`, `idle`).
- **Typed operations come from the domain crates.** The executor runs the operations an `OperationSet` holds. The rewrite engine is reached through the `TransactionPort` trait, which the writer packets implement over `hoi4-txn`.
