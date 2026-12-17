import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { ideaWriteRequestSchema } from '../schemas/idea-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.idea_write`: the engine operation previews, or checks and writes, in one call. */
export function registerIdeaWriteJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(operations, engine, 'hoi4.idea_write', ideaWriteRequestSchema);
}
