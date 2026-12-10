import { z } from 'zod/v4';
import {
  callWritePlan,
  replacementSchema,
  type SourceByteReplacement,
} from '../script-write/engine-plan.js';
import type { CountryWriteRequest } from '../schemas/country-write.js';

/**
 * The per-file edits behind `hoi4.country_write` (packet T1). The engine plans each file of the
 * country (`hoi4-script-write`, op `country_write.plan`): the tag line, the country file, the
 * colours entry, the history file and the bookmark entry. Every byte outside the touched values
 * comes back as it was read, and a layout the edit cannot place safely is refused with the reason.
 */

export type CountryTarget = 'tags' | 'country' | 'colors' | 'history' | 'bookmark';
export type CountryOperation = 'add' | 'update' | 'remove';

interface Rgb {
  r: number;
  g: number;
  b: number;
}

/** The engine's input: the tool input reshaped, plus what the game defines for the checks. */
export interface CountryEngineInput {
  operation: CountryOperation;
  target: CountryTarget;
  tag: string;
  /** The country file's path under common/, for the tag line. */
  countryFile?: string;
  graphicalCulture?: { gfx: string; twoD: string };
  color?: Rgb;
  colorUi?: Rgb;
  history?: CountryWriteRequest['history'];
  bookmark?: Omit<NonNullable<CountryWriteRequest['bookmark']>, 'file'>;
  known: {
    tags: string[];
    reservedNames: string[];
    states: number[];
    cultures: string[];
    ideologies: string[];
  };
}

export interface CountryFilePlan {
  target: CountryTarget;
  path: string;
  action: 'create' | 'modify' | 'delete' | 'unchanged';
  edits: SourceByteReplacement[];
  /** The file after the edit, in its own encoding; empty for a deletion. */
  bytes: Buffer;
  /** A unified diff of the file, empty when nothing changed. */
  diff: string;
}

const planSchema = z.object({
  operation: z.enum(['add', 'update', 'remove']),
  target: z.enum(['tags', 'country', 'colors', 'history', 'bookmark']),
  tag: z.string(),
  path: z.string(),
  action: z.enum(['create', 'modify', 'delete', 'unchanged']),
  edits: z.array(replacementSchema),
});

/** The plan of one file: `source` is its bytes, absent when the call creates it. */
export async function planCountryFile(
  path: string,
  input: CountryEngineInput,
  source: Uint8Array | undefined,
): Promise<CountryFilePlan> {
  const answer = await callWritePlan({
    op: 'country_write.plan',
    path,
    input: { ...input },
    ...(source === undefined ? {} : { source }),
    result: planSchema,
  });
  return {
    target: answer.result.target,
    path: answer.result.path,
    action: answer.result.action,
    edits: answer.result.edits,
    bytes: answer.bytes,
    diff: answer.diff,
  };
}
