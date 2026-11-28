import { z } from 'zod/v4';
import { callEngineOperation } from '../core/engine-operation.js';
import { DIFF_CONTEXT_LINES, unifiedTextDiff } from '../core/diff.js';
import { decodeSource } from '../core/source/encoding.js';
import {
  callWritePlan,
  replacementSchema,
  type SourceByteReplacement,
} from '../script-write/engine-plan.js';
import type { OobFacts } from './facts.js';
import type { OobWriteRequest } from '../schemas/oob-write.js';

/**
 * The edit behind `hoi4.oob_write` (packet T2): add, replace or remove one division template,
 * division, fleet or air-wing block of a `history/units/*.txt` file and nothing else. The engine
 * plans it (`hoi4-script-write`, ADR 0089): every byte outside the touched block comes back as it
 * was read, and a layout it cannot place safely is refused with the reason.
 */

export type OobWriteInput = Pick<
  OobWriteRequest,
  'operation' | 'kind' | 'target' | 'select' | 'template' | 'division' | 'fleet' | 'airWings'
>;

export interface OobWritePlan {
  operation: 'add' | 'replace' | 'remove';
  kind: 'division_template' | 'division' | 'fleet' | 'air_wings';
  id: string;
  path: string;
  text: string;
  bytes: Buffer;
  edit: SourceByteReplacement;
  diff: string;
  untouchedDefinitions: number;
  template: {
    regiments: number;
    support: number;
    combatWidth: number;
    columns: number;
  } | null;
  warnings: Array<{ code: string; message: string }>;
}

const planSchema = z.object({
  operation: z.enum(['add', 'replace', 'remove']),
  kind: z.enum(['division_template', 'division', 'fleet', 'air_wings']),
  id: z.string(),
  path: z.string(),
  edit: replacementSchema,
  untouchedDefinitions: z.number().int().nonnegative(),
  template: z
    .object({
      regiments: z.number().int(),
      support: z.number().int(),
      combatWidth: z.number(),
      columns: z.number().int(),
    })
    .nullable(),
  warnings: z.array(z.object({ code: z.string(), message: z.string() })),
});

/** The plan for an existing file (its bytes), or for a new one (`source` absent). */
export async function planOobWrite(
  path: string,
  input: OobWriteInput,
  facts: OobFacts,
  source: Uint8Array | undefined,
): Promise<OobWritePlan> {
  const answer = await callWritePlan({
    op: 'oob_write.plan',
    path,
    input: { ...input },
    facts,
    ...(source === undefined ? {} : { source }),
    result: planSchema,
  });
  return { ...answer.result, text: answer.text, bytes: answer.bytes, diff: answer.diff };
}

export interface OobWirePlan {
  path: string;
  bytes: Buffer;
  diff: string;
  /** False when the history file already had the line. */
  changed: boolean;
  previousOob: string | null;
}

const wireSchema = z.object({
  path: z.string(),
  edit: replacementSchema.nullable(),
  previous: z.string().nullable(),
});

/** The country history file with `oob = "<stem>"` set. */
export async function planWireOob(
  path: string,
  stem: string,
  source: Uint8Array,
): Promise<OobWirePlan> {
  const answer = await callEngineOperation({
    op: 'oob_write.wire',
    body: { path, stem },
    payload: Buffer.from(source),
    result: wireSchema,
  });
  const before = decodeSource(source).text;
  const after = decodeSource(answer.payload).text;
  return {
    path,
    bytes: answer.payload,
    changed: answer.result.edit !== null,
    previousOob: answer.result.previous,
    diff: unifiedTextDiff(before, after, `a/${path}`, `b/${path}`, {
      context: DIFF_CONTEXT_LINES,
    }),
  };
}
