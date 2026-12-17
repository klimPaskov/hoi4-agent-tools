import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { characterWriteRequestSchema } from '../schemas/character-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.character_write`: the engine operation previews, or checks and writes, in one call. */
export function registerCharacterWriteJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(operations, engine, 'hoi4.character_write', characterWriteRequestSchema);
}
