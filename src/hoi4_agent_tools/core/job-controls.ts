import { z } from 'zod/v4';
import type { CoreEngine } from './engine.js';
import { callEngineOperation } from './engine-operation.js';
import { ServiceError } from './result.js';
import { errorResult, strictOperationResultSchema, toolResult } from './operation-result.js';
import { resolveOperationWorkspaceId, type OperationContext } from './operation-context.js';
import type { ResolvedWorkspace } from './workspace.js';
import { workspaceIdSchema } from '../schemas/common.js';

const jobIdSchema = z.string().regex(/^job_[a-f0-9]{64}$/u);
export const jobReferenceSchema = z
  .object({ workspaceId: workspaceIdSchema, jobId: jobIdSchema })
  .strict();
const jobStatusDataSchema = z
  .object({
    jobId: jobIdSchema,
    toolName: z.string().max(256),
    status: z.enum(['queued', 'running', 'reconciling', 'completed', 'cancelled', 'failed']),
    revision: z.number().int().min(0),
    createdAt: z.iso.datetime(),
    updatedAt: z.iso.datetime(),
    cancelRequested: z.boolean(),
    resultReady: z.boolean(),
    progress: z
      .object({
        completed: z.number().nonnegative(),
        total: z.number().nonnegative().optional(),
        message: z.string().max(4096),
      })
      .strict()
      .optional(),
    failure: z
      .object({
        code: z.string().max(256),
        message: z.string().max(4096),
        /**
         * The refusal's public details, unchanged. Details over 64 KiB of canonical JSON are
         * replaced by `{ truncated: true, originalBytes, maximumBytes, omittedKeyCount,
         * omittedKeys, details }`. Absent when the refusal carried none.
         */
        details: z.record(z.string().max(256), z.unknown()).optional(),
      })
      .strict()
      .optional(),
  })
  .strict();
export const jobStatusOutputSchema = strictOperationResultSchema(jobStatusDataSchema);
export type JobControlName = 'hoi4.job_inspect' | 'hoi4.job_cancel';

export function isJobControlTool(name: string): name is JobControlName {
  return name === 'hoi4.job_inspect' || name === 'hoi4.job_cancel';
}

/** Bounded control traffic never acquires execution capacity or starts a worker. */
/**
 * The answer of `tool.job_inspect` and `tool.job_cancel`: the status as an operation result, or,
 * for a completed job, the stored tool result with the job entry in `_meta`.
 */
const jobControlAnswerSchema = z.union([
  z.object({ operationResult: z.record(z.string(), z.json()) }).strict(),
  z.object({ toolResult: z.record(z.string(), z.json()) }).strict(),
]);

/** The workspace as the engine's tool contract names it (`ToolWorkspace` in hoi4-core). */
function engineWorkspace(workspace: ResolvedWorkspace): Record<string, unknown> {
  return {
    id: workspace.id,
    name: workspace.name,
    modRoot: workspace.modRoot,
    ...(workspace.gameRoot === undefined ? {} : { gameRoot: workspace.gameRoot }),
    dependencyRoots: workspace.dependencyRoots,
    dlcLayers: workspace.dlcLayers,
    artifactRoot: workspace.artifactRoot,
    cacheRoot: workspace.cacheRoot,
    writeEnabled: workspace.writeEnabled,
    workspaceIdentity: workspace.workspaceIdentity,
    ownerIdentity: workspace.ownerIdentity,
  };
}

/**
 * Bounded control traffic never acquires execution capacity or starts a worker. The persistent
 * job store, its authorization checks and the status shaping live in the engine (`hoi4-jobs`);
 * this class resolves the workspace and the caller and forwards the call, with no fallback.
 */
export class JobControlService {
  constructor(private readonly engine: CoreEngine) {}

  async call(
    name: JobControlName,
    input: unknown,
    context: OperationContext,
    signal?: AbortSignal,
  ): Promise<Record<string, unknown>> {
    const parsed = jobReferenceSchema.parse(input);
    let workspaceId = parsed.workspaceId;
    try {
      signal?.throwIfAborted();
      workspaceId = await resolveOperationWorkspaceId(
        this.engine,
        context,
        parsed.workspaceId,
        signal,
      );
      const state = this.engine.resolver.serverState();
      if (state === undefined)
        throw new ServiceError(
          'JOB_STORAGE_UNAVAILABLE',
          'Persistent jobs require operator-owned server state',
        );
      const { result } = await callEngineOperation({
        op: name === 'hoi4.job_cancel' ? 'tool.job_cancel' : 'tool.job_inspect',
        body: {
          arguments: { workspaceId, jobId: parsed.jobId },
          workspace: engineWorkspace(this.engine.resolver.get(workspaceId, context.principal)),
          ...(context.principal === undefined ? {} : { principal: context.principal }),
          ...(context.scopes === undefined ? {} : { scopes: [...context.scopes] }),
          serverStateRoot: state.root,
        },
        result: jobControlAnswerSchema,
        ...(signal === undefined ? {} : { options: { signal } }),
      });
      return 'toolResult' in result ? result.toolResult : toolResult(result.operationResult as never);
    } catch (error) {
      if (signal?.aborted) throw error;
      return errorResult(error, workspaceId);
    }
  }
}
