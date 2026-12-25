import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { oobWriteRequestSchema } from '../schemas/oob-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.oob_write`: the engine operation previews, or checks and writes, in one call. */
export function registerOobWriteJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(operations, engine, 'hoi4.oob_write', oobWriteRequestSchema);
}
