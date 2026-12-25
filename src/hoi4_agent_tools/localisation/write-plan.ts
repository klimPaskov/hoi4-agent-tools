import { z } from 'zod/v4';
import { callEngineOperation } from '../core/engine-operation.js';
import { ServiceError } from '../core/result.js';
import type { ResolvedWorkspace } from '../core/workspace.js';
import {
  localisationWriteDataSchema,
  type LocalisationWriteData,
  type LocalisationWriteRequest,
} from '../schemas/localisation-write.js';

/**
 * The plan of `hoi4.localisation_write`, made by the shared Rust engine (`hoi4-script-write`,
 * `localisation_write.plan`): it reads the localisation of the mod and of the layers below it,
 * edits line by line so every untouched byte stays, and writes nothing. A missing engine is
 * `ENGINE_UNAVAILABLE`, with no TypeScript fallback.
 */

/** A whole-mod audit of a large mod reads every localisation file and the mod's script. */
const PLAN_TIMEOUT_MS = 180_000;

const changeSchema = z.object({
  kind: z.enum([
    'add_key',
    'replace_key',
    'override_key',
    'create_file',
    'add_bom',
    'reencode_utf16',
    'fix_quote',
    'copy_missing_key',
  ]),
  key: z.string().optional(),
  line: z.number().int().optional(),
});
export type PlannedChange = z.infer<typeof changeSchema>;
export type ChangeKind = PlannedChange['kind'];

const count = z.number().int().nonnegative();

const planSchema = z.object({
  files: z.array(
    z.object({
      /** Mod-relative path with forward slashes. */
      path: z.string(),
      action: z.enum(['create', 'update']),
      changes: z.array(changeSchema),
      afterBytes: count,
      beforeBytes: count.nullable(),
    }),
  ),
  skipped: z.array(z.object({ key: z.string(), reason: z.string() })),
  unfixable: z.array(
    z.object({
      kind: z.string(),
      path: z.string().optional(),
      key: z.string().optional(),
      reason: z.string(),
    }),
  ),
  notes: z.array(z.string()),
  /** Mod files whose content the plan depends on, for the stale-source check at apply time. */
  consulted: z.array(z.object({ path: z.string(), sha256: z.string() })),
  counts: z.object({
    keysAdded: count,
    keysReplaced: count,
    keysOverridden: count,
    bomsAdded: count,
    quotesFixed: count,
    keysCopied: count,
  }),
  /** The tool's data, bounded so the whole result stays under the wire budget. */
  data: localisationWriteDataSchema,
});

type EnginePlan = z.infer<typeof planSchema>;

export type PlannedFile = Omit<EnginePlan['files'][number], 'afterBytes' | 'beforeBytes'> & {
  before: Buffer | null;
  after: Buffer;
};

export type LocalisationPlan = Omit<EnginePlan, 'files' | 'data'> & {
  files: PlannedFile[];
  data: LocalisationWriteData;
};

export type UndefinedKeyReport =
  | { available: true; keys: Array<{ key: string; path?: string }>; total: number }
  | { available: false; reason: string };

export interface PlanOptions {
  workspace: ResolvedWorkspace;
  signal?: AbortSignal;
  /** Whether the returned data says the change is applied. */
  applied?: boolean;
  /** Replaces the engine's audit for keys the script uses and no language defines (tests). */
  undefinedKeys?: () => Promise<UndefinedKeyReport>;
}

async function plan(
  options: PlanOptions,
  input: Record<string, unknown>,
): Promise<LocalisationPlan> {
  const { workspace, signal } = options;
  signal?.throwIfAborted();
  const answer = await callEngineOperation({
    op: 'localisation_write.plan',
    body: {
      ...input,
      modRoot: workspace.modRoot,
      ...(workspace.gameRoot === undefined ? {} : { gameRoot: workspace.gameRoot }),
      dependencies: workspace.dependencyRoots,
      layers: workspace.roots
        .filter(({ kind }) => kind === 'game' || kind === 'dlc' || kind === 'dependency')
        .map((root) => root.path),
      includeDlc: workspace.dlcLayers.length > 0,
      applied: options.applied ?? false,
      ...(options.undefinedKeys === undefined
        ? {}
        : { undefinedKeys: await options.undefinedKeys() }),
    },
    result: z.object({ planBytes: count }),
    options: { timeoutMs: PLAN_TIMEOUT_MS, ...(signal === undefined ? {} : { signal }) },
  });
  let offset = answer.result.planBytes;
  const parsed = planSchema.safeParse(
    JSON.parse(answer.payload.subarray(0, offset).toString('utf8')),
  );
  if (!parsed.success)
    throw new ServiceError(
      'ENGINE_UNAVAILABLE',
      'hoi4-engine localisation_write.plan answered out of shape',
      { op: 'localisation_write.plan', reason: 'invalid_response' },
    );
  const take = (length: number): Buffer => answer.payload.subarray(offset, (offset += length));
  return {
    ...parsed.data,
    files: parsed.data.files.map(({ afterBytes, beforeBytes, ...file }) => {
      const after = take(afterBytes);
      return { ...file, after, before: beforeBytes === null ? null : take(beforeBytes) };
    }),
  };
}

export function planAdd(
  options: PlanOptions,
  input: Pick<LocalisationWriteRequest, 'entries' | 'language' | 'file' | 'replace'>,
): Promise<LocalisationPlan> {
  return plan(options, {
    mode: 'add',
    language: input.language,
    ...(input.file === undefined ? {} : { file: input.file }),
    replace: input.replace,
    entries: input.entries ?? [],
  });
}

export function planFix(
  options: PlanOptions,
  input: Pick<LocalisationWriteRequest, 'fixes' | 'paths'>,
): Promise<LocalisationPlan> {
  return plan(options, {
    mode: 'fix',
    language: 'english',
    fixes: input.fixes,
    paths: input.paths ?? [],
  });
}
