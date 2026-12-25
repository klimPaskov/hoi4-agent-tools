import { z } from 'zod/v4';
import { callEngineOperation } from './engine-operation.js';
import type { ServiceResult } from './result.js';
import type { ResolvedWorkspace } from './workspace.js';
import { PACKAGE_VERSION } from '../version.js';

/**
 * One MCP tool answered by one engine operation (ADR 0091, contract `hoi4-core::tool`). The engine
 * answers the `ServiceResult` before MCP shaping, or an upper-case refusal that reaches the caller
 * as the same `ServiceError` the TypeScript service threw. There is no fallback: a missing engine
 * is `ENGINE_UNAVAILABLE`.
 */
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
  blockers: z.array(z.looseObject({})),
  data: z.looseObject({}),
});

export interface ToolEngineCall {
  op: string;
  workspace: ResolvedWorkspace;
  arguments: Record<string, unknown>;
  scanMaxFiles: number;
  scanMaxBytes: number;
  scanMaxFileBytes: number;
  signal?: AbortSignal | undefined;
}

/** `tool.<name>`: the operation of an MCP tool (`hoi4.<name>`). */
export function toolOperationName(tool: string): string {
  return `tool.${tool.replace(/^hoi4[._]/u, '')}`;
}

export async function callToolOperation<T = Record<string, unknown>>(
  call: ToolEngineCall,
): Promise<ServiceResult<T>> {
  const { result } = await callEngineOperation({
    op: call.op,
    body: {
      arguments: call.arguments,
      workspace: {
        ...call.workspace,
        toolVersion: PACKAGE_VERSION,
        scanLimits: {
          maxFiles: call.scanMaxFiles,
          maxBytes: call.scanMaxBytes,
          maxFileBytes: call.scanMaxFileBytes,
        },
      },
    },
    result: serviceResultSchema,
    ...(call.signal === undefined ? {} : { options: { signal: call.signal } }),
  });
  return result as unknown as ServiceResult<T>;
}
