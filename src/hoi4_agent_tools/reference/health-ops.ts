import { z } from 'zod/v4';
import type { CoreEngine } from '../core/engine.js';
import { callEngineOperation } from '../core/engine-operation.js';
import type { ServiceResult } from '../core/result.js';
import type { ResolvedWorkspace } from '../core/workspace.js';

/**
 * The tools of `hoi4-health` in the Rust engine (packet at5-health, ADR 0091): each is one engine
 * operation `tool.<name>` that does the whole tool and answers its `ServiceResult`. The engine
 * has no TypeScript fallback.
 */
export const HEALTH_ENGINE_TOOLS = new Set([
  'hoi4.script_validate',
  'hoi4.script_guard',
  'hoi4.mod_health',
  'hoi4.error_log',
  'hoi4.explain_error',
]);

/** An audit of a large mod reads every file of every layer and validates its scripts. */
const HEALTH_TIMEOUT_MS = 300_000;

const serviceResultSchema = z.looseObject({
  status: z.string(),
  code: z.string(),
  workspaceId: z.string(),
  data: z.unknown(),
});

/** `hoi4.<name>` as the operation `tool.<name>`. */
export function healthOperation(tool: string): string {
  return `tool.${tool.slice('hoi4.'.length)}`;
}

/**
 * Calls the engine operation of a health tool. Besides `arguments` and `workspace` the body
 * carries `config`: the server settings the tools read (the game's user folder, where
 * `error.log` lives, and the scan ceilings).
 */
export async function callHealthTool(
  engine: CoreEngine,
  tool: string,
  workspace: ResolvedWorkspace,
  args: unknown,
  signal?: AbortSignal,
): Promise<ServiceResult<unknown>> {
  const configuration = engine.resolver.config();
  const answer = await callEngineOperation({
    op: healthOperation(tool),
    body: {
      arguments: args,
      workspace,
      config: {
        ...(configuration.gameUserRoot === undefined
          ? {}
          : { gameUserRoot: configuration.gameUserRoot }),
        scanMaxFiles: configuration.scanMaxFiles,
        scanMaxBytes: configuration.scanMaxBytes,
        scanMaxFileBytes: configuration.scanMaxFileBytes,
      },
    },
    result: serviceResultSchema,
    options: { timeoutMs: HEALTH_TIMEOUT_MS, ...(signal === undefined ? {} : { signal }) },
  });
  return answer.result as unknown as ServiceResult<unknown>;
}
