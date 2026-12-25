import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { countryWriteRequestSchema } from '../schemas/country-write.js';
import { registerEngineWriteJob } from '../script-write/tool-operation.js';

/** Registers `hoi4.country_write`: the engine operation previews, or checks and writes, in one call. */
export function registerCountryWriteJobs(operations: JobOperations, engine: CoreEngine): void {
  registerEngineWriteJob(operations, engine, 'hoi4.country_write', countryWriteRequestSchema);
}
