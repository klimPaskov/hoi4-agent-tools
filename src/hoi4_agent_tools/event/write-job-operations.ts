import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { eventWriteRequestSchema } from '../schemas/event-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.event_write`: the engine operation previews, or checks and writes, in one call. */
export function registerEventWriteJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(operations, engine, 'hoi4.event_write', eventWriteRequestSchema);
}
