import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { localisationWriteRequestSchema } from '../schemas/localisation-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.localisation_write`: the engine operation previews, or checks and writes, in one call. */
export function registerLocalisationJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(
    operations,
    engine,
    'hoi4.localisation_write',
    localisationWriteRequestSchema,
  );
}
