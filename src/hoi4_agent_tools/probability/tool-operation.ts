import { z } from 'zod/v4';
import { callEngineOperation } from '../core/engine-operation.js';
import { ServiceError, type ServiceResult } from '../core/result.js';
import type { ResolvedWorkspace } from '../core/workspace.js';

/**
 * The probability tools run in the Rust engine (ADR 0091, packet at5-p7): `tool.probability_inspect`
 * and `tool.probability_analyze` take the tool arguments and the resolved workspace and answer the
 * `OperationResult` object the TypeScript service returned before `toolResult` shaped it. There is
 * no fallback: a missing engine is `ENGINE_UNAVAILABLE`, and an operation's own refusal keeps its
 * upper-case code.
 */
export type ProbabilityToolName = 'hoi4.probability_inspect' | 'hoi4.probability_analyze';

const OPERATIONS: Readonly<Record<ProbabilityToolName, string>> = {
  'hoi4.probability_inspect': 'tool.probability_inspect',
  'hoi4.probability_analyze': 'tool.probability_analyze',
};

/** A whole-domain analysis can take minutes; the default request timeout is two. */
const PROBABILITY_TOOL_TIMEOUT_MS = 600_000;

const blockerSchema = z.looseObject({ code: z.string(), message: z.string() });

/** The shape of every `ServiceResult`; the engine does not shorten the lists for MCP. */
const serviceResultSchema = z.looseObject({
  status: z.enum(['ok', 'blocked', 'error']),
  code: z.string(),
  workspaceId: z.string(),
  filesScanned: z.array(z.string()),
  proposedFiles: z.array(z.string()),
  changedFiles: z.array(z.string()),
  diagnostics: z.array(z.looseObject({})),
  artifacts: z.array(z.looseObject({})),
  validation: z.looseObject({ passed: z.boolean(), checks: z.array(z.looseObject({})) }),
  blockers: z.array(blockerSchema),
  data: z.unknown(),
});

/** Runs one probability tool on the engine and returns its operation result. */
export async function callProbabilityTool(
  name: ProbabilityToolName,
  args: Record<string, unknown>,
  workspace: ResolvedWorkspace,
  options: { signal?: AbortSignal; timeoutMs?: number } = {},
): Promise<ServiceResult<unknown>> {
  const op = OPERATIONS[name];
  const { result } = await callEngineOperation({
    op,
    // The body of `hoi4_core::tool::ToolRequest`: the arguments and the resolved workspace, with
    // every field of `ResolvedWorkspace` (roots and registration included).
    body: { arguments: args, workspace: JSON.parse(JSON.stringify(workspace)) as unknown },
    result: z.looseObject({}),
    options: {
      timeoutMs: options.timeoutMs ?? PROBABILITY_TOOL_TIMEOUT_MS,
      ...(options.signal === undefined ? {} : { signal: options.signal }),
    },
  });
  const parsed = serviceResultSchema.safeParse(result);
  if (!parsed.success)
    throw new ServiceError('ENGINE_UNAVAILABLE', `hoi4-engine ${op} answered out of shape`, {
      op,
      reason: 'invalid_response',
    });
  return parsed.data as unknown as ServiceResult<unknown>;
}
