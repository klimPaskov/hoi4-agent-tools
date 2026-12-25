import { z } from 'zod/v4';
import type { CoreEngine } from '../core/engine.js';
import type { JobOperations } from '../core/job-executor.js';
import { errorResult, toolResult } from '../core/operation-result.js';
import { ServiceError } from '../core/result.js';
import {
  probabilityAnalyzeRequestSchema,
  probabilityInspectRequestSchema,
} from '../schemas/probability-requests.js';
import { callProbabilityTool, type ProbabilityToolName } from './tool-operation.js';

const wireResult = z.record(z.string(), z.json());

/**
 * Registers the probability tools. Each runs in the Rust engine as `tool.probability_inspect` or
 * `tool.probability_analyze` (ADR 0091 amendment, packet at5-p7), with no TypeScript fallback.
 */
export function registerProbabilityJobs(operations: JobOperations, engine: CoreEngine): void {
  function register<Input extends { workspaceId: string }>(
    name: ProbabilityToolName,
    schema: z.ZodType<Input>,
    message: string,
  ): void {
    operations.registerRead(name, schema, async (input, context) => {
      try {
        if (input.workspaceId !== 'current' && input.workspaceId !== context.workspaceId)
          throw new ServiceError(
            'JOB_ARGUMENT_SCOPE_MISMATCH',
            'The request workspace does not match the authorized job workspace',
          );
        await context.progress({ completed: 0, total: 3, message });
        const workspace = engine.resolver.get(context.workspaceId, context.principal);
        const result = await callProbabilityTool(
          name,
          { ...(input as Record<string, unknown>), workspaceId: context.workspaceId },
          workspace,
          { signal: context.signal },
        );
        await context.progress({
          completed: 3,
          total: 3,
          message: 'Probability operation complete',
        });
        const wire = wireResult.parse(JSON.parse(JSON.stringify(toolResult(result))) as unknown);
        const revision =
          result.data !== null &&
          typeof result.data === 'object' &&
          'sourceRevision' in result.data &&
          typeof result.data.sourceRevision === 'string'
            ? result.data.sourceRevision
            : undefined;
        if (revision !== undefined) await context.stageResult(wire, { sourceRevision: revision });
        return wire;
      } catch (error) {
        if (context.signal.aborted) throw error;
        return wireResult.parse(
          JSON.parse(JSON.stringify(errorResult(error, context.workspaceId))) as unknown,
        );
      }
    });
  }
  register(
    'hoi4.probability_inspect',
    probabilityInspectRequestSchema,
    'Inspecting and evaluating weighted source',
  );
  register(
    'hoi4.probability_analyze',
    probabilityAnalyzeRequestSchema,
    'Analyzing weighted source',
  );
}
