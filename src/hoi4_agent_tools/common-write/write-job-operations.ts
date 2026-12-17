import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { commonWriteRequestSchema } from '../schemas/common-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.common_write`: the engine operation previews, or checks and writes, in one call. */
export function registerCommonWriteJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(operations, engine, 'hoi4.common_write', commonWriteRequestSchema);
}
