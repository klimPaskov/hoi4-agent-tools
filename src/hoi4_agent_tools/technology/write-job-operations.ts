import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { techWriteRequestSchema } from '../schemas/tech-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.tech_write`: the engine operation previews, or checks and writes, in one call. */
export function registerTechWriteJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(operations, engine, 'hoi4.tech_write', techWriteRequestSchema);
}
