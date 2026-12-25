import { z } from 'zod/v4';
import type { CoreEngine } from '../core/engine.js';
import { callEngineOperation } from '../core/engine-operation.js';
import type { ServiceResult } from '../core/result.js';
import type { MapInspectToolRequest } from '../schemas/map-requests.js';
import { MAP_VIEW_FIELDS } from '../schemas/map-requests.js';
import { PACKAGE_VERSION } from '../version.js';
import type { MapOperationContext } from './tool-operations.js';

/**
 * `hoi4.map_inspect` on the engine (`tool.map_inspect`, ADR 0091 amendment of 2026-12-10,
 * packet at5-map). The engine scans the workspace, builds the map index, validates it and
 * publishes the artifacts itself, and answers the `OperationResult` before MCP shaping. A
 * missing engine or an answer out of shape is `ENGINE_UNAVAILABLE`; nothing falls back.
 *
 * The engine answers the lookup, the rendered views and the full inspection with validation,
 * catalog, matches, selected records, row runs, the overview and the baseline fingerprint. A
 * request with a part it does not answer yet (references, quality, lands, allocation previews or
 * the border-quality overlay) still runs in TypeScript until that part is ported.
 */
export const MAP_INSPECT_TOOL_OP = 'tool.map_inspect';

const toolResultSchema = z.looseObject({
  status: z.literal('ok'),
  code: z.string(),
  workspaceId: z.string(),
  filesScanned: z.array(z.string()),
  proposedFiles: z.array(z.string()),
  changedFiles: z.array(z.string()),
  diagnostics: z.array(z.record(z.string(), z.unknown())),
  artifacts: z.array(z.record(z.string(), z.unknown())),
  validation: z.looseObject({ passed: z.boolean(), checks: z.array(z.unknown()) }),
  blockers: z.array(z.unknown()),
  data: z.record(z.string(), z.unknown()),
});

/** Whether the engine answers this inspection whole. */
export function engineAnswersMapInspect(input: MapInspectToolRequest): boolean {
  if (MAP_VIEW_FIELDS.some((field) => input[field] !== undefined))
    return !(input.overlays ?? []).includes('border-quality');
  if (input.lookupOnly) return true;
  return (
    !input.references && !input.quality && !input.lands && input.allocationRequests.length === 0
  );
}

export async function engineInspectMap(
  engine: CoreEngine,
  input: MapInspectToolRequest,
  context: MapOperationContext,
): Promise<ServiceResult<Record<string, unknown>>> {
  context.signal?.throwIfAborted();
  await context.progress(0, 3, 'Inspecting and validating the map');
  await engine.resolver.refreshDescriptors(context.workspaceId, context.principal);
  const workspace = engine.resolver.get(context.workspaceId, context.principal);
  const config = engine.resolver.config();
  const { workspaceId: _workspaceId, ...argumentsWithoutWorkspace } = input;
  const answer = await callEngineOperation({
    op: MAP_INSPECT_TOOL_OP,
    body: {
      arguments: argumentsWithoutWorkspace,
      workspace: JSON.parse(JSON.stringify(workspace)) as unknown,
      toolVersion: PACKAGE_VERSION,
      scanLimits: {
        maxFiles: config.scanMaxFiles,
        maxBytes: config.scanMaxBytes,
        maxFileBytes: config.scanMaxFileBytes,
      },
      artifactLimits: {
        maxBytes: config.artifactMaxBytes,
        maxEntries: config.artifactMaxEntries,
        maxSingleBytes: config.artifactMaxSingleBytes,
      },
    },
    result: toolResultSchema,
    ...(context.signal === undefined ? {} : { options: { signal: context.signal } }),
  });
  await context.progress(
    3,
    3,
    MAP_VIEW_FIELDS.some((field) => input[field] !== undefined)
      ? 'Map render complete'
      : input.lookupOnly
        ? 'Map lookup complete'
        : 'Map inspection complete',
  );
  return answer.result as unknown as ServiceResult<Record<string, unknown>>;
}
