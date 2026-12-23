import { freemem } from 'node:os';
import { ServiceError } from './result.js';

const GIB = 1024 ** 3;

/**
 * The error for an engine process that ended without an answer. Rust prints one fixed line when
 * the system refuses it memory; that is not a broken installation, and the person can fix it.
 */
export function engineEndedWithoutAnswer(
  op: string,
  status: number | null,
  stderr: string,
  details: Record<string, unknown>,
): ServiceError {
  if (/memory allocation of \d+ bytes failed/u.test(stderr))
    return new ServiceError(
      'ENGINE_OUT_OF_MEMORY',
      `This computer has too little free memory for this step (${(freemem() / GIB).toFixed(1)} GB free now). Close other programs and call again; a map edit on a map of the base game's size needs about 6 GB of free memory`,
      { ...details, reason: 'out_of_memory' },
    );
  return new ServiceError(
    'ENGINE_UNAVAILABLE',
    `hoi4-engine ${op} gave no answer (exit ${status ?? 'none'}): ${stderr.slice(-300)}`,
    { ...details, reason: 'invalid_output' },
  );
}
