import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { decisionWriteRequestSchema } from '../schemas/decision-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.decision_write`: the engine operation previews, or checks and writes, in one call. */
export function registerDecisionWriteJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(operations, engine, 'hoi4.decision_write', decisionWriteRequestSchema);
}
