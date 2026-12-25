import { z } from 'zod/v4';
import type { CoreEngine } from '../core/engine.js';
import { callEngineOperation } from '../core/engine-operation.js';
import { inlinePicture } from '../core/inline-picture.js';
import { setInlineImages } from '../core/operation-result.js';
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
 * The engine answers every inspection whole. The one thing it leaves to this side is the inline
 * picture of the answer, scaled here from the PNG artifact the engine stored.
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

/** The picture an inspection carries inline: the rendered view, or the overview. */
async function inlineMapPicture(
  engine: CoreEngine,
  result: ServiceResult<Record<string, unknown>>,
  context: MapOperationContext,
): Promise<void> {
  const prefix = result.code === 'MAP_RENDERED' ? 'map-' : 'map-overview.';
  if (result.code !== 'MAP_RENDERED' && result.data?.overviewRendered !== true) return;
  const picture = result.artifacts.find(
    ({ name }) => name.startsWith(prefix) && name.endsWith('.png'),
  );
  if (picture === undefined) return;
  const config = engine.resolver.config();
  const stored = await engine.artifacts.readLogical(
    engine.resolver.get(context.workspaceId, context.principal),
    picture.uri,
    { mimeType: 'image/png', maxBytes: config.artifactMaxSingleBytes, maxChunks: 1_024 },
    context.signal,
  );
  setInlineImages(result, [await inlinePicture(stored.bytes)]);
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
  const result = answer.result as unknown as ServiceResult<Record<string, unknown>>;
  await inlineMapPicture(engine, result, context);
  return result;
}
