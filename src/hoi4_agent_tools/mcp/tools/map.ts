import { registerLegacyTaskTools } from '../server/legacy-task-tools.js';
import type { TaskToolDefinition } from '../server/task-tool-definition.js';
import type { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';

import { z } from 'zod/v4';
import type { CoreEngine } from '../../core/engine.js';
import { mapInspectRequestSchema, mapRewriteRequestSchema } from '../../schemas/map-requests.js';
import { NATURAL_LAND_KINDS, NATURAL_LANDS_INLINE_LIMIT } from '../../map/natural-lands.js';
import type { ServerContext } from '../server/base-tools.js';
import {
  allocationEvidenceSchema,
  bitmapRenderHashesSchema,
  nonNegativeIntegerSchema,
  operationBlockerDataSchema,
  sha256Schema,
} from '../server/output-schemas.js';
import { strictOperationResultSchema } from '../server/result.js';

const changedBoundsSchema = z
  .object({
    minX: nonNegativeIntegerSchema,
    minY: nonNegativeIntegerSchema,
    maxX: nonNegativeIntegerSchema,
    maxY: nonNegativeIntegerSchema,
    count: nonNegativeIntegerSchema,
  })
  .strict();
const recordDiffSchema = z
  .object({
    key: z.string().max(256),
    before: z.string().max(512).nullable(),
    after: z.string().max(512).nullable(),
  })
  .strict();
const membershipDiffSchema = z
  .object({
    provinceId: nonNegativeIntegerSchema,
    before: z.array(nonNegativeIntegerSchema).max(32),
    after: z.array(nonNegativeIntegerSchema).max(32),
  })
  .strict();
const mapSemanticDiffSchema = z
  .object({
    definitions: z
      .array(
        z
          .object({
            id: nonNegativeIntegerSchema,
            before: z.string().max(512).nullable(),
            after: z.string().max(512).nullable(),
          })
          .strict(),
      )
      .max(20),
    stateMembership: z.array(membershipDiffSchema).max(20),
    regionMembership: z.array(membershipDiffSchema).max(20),
    states: z.array(recordDiffSchema).max(20),
    ports: z.array(recordDiffSchema).max(20),
    buildingPositions: z.array(recordDiffSchema).max(20),
    unitPositions: z.array(recordDiffSchema).max(20),
    weatherPositions: z.array(recordDiffSchema).max(20),
    entityLocators: z.array(recordDiffSchema).max(20),
    supplyNodes: z.array(recordDiffSchema).max(20),
    railways: z.array(recordDiffSchema).max(20),
    adjacencies: z.array(recordDiffSchema).max(20),
    normalAdjacencies: z.array(recordDiffSchema).max(20),
    supplyNodesChanged: z.boolean(),
    railwaysChanged: z.boolean(),
    adjacenciesChanged: z.boolean(),
    normalAdjacenciesChanged: z.boolean(),
  })
  .strict();
const borderRunSchema = z
  .object({
    sides: z.tuple([z.string().max(64), z.string().max(64)]),
    from: z.object({ x: nonNegativeIntegerSchema, y: nonNegativeIntegerSchema }).strict(),
    to: z.object({ x: nonNegativeIntegerSchema, y: nonNegativeIntegerSchema }).strict(),
    edges: nonNegativeIntegerSchema,
    chord: z.number().nonnegative(),
  })
  .strict();
const borderLayerSummarySchema = z
  .object({
    layer: z.string().max(32),
    status: z.enum(['ok', 'not-meaningful', 'too-short', 'no-borders']),
    groups: nonNegativeIntegerSchema,
    borderEdges: nonNegativeIntegerSchema,
    coastEdges: nonNegativeIntegerSchema,
    alignment: z.number().nullable(),
    baseRate: z.number(),
    enrichment: z.number().nullable(),
    naturalShare: z.number().nullable(),
    naturalShareWithCoast: z.number().nullable(),
    straightFraction: z.number().nullable(),
    longRunShare: z.number().nullable(),
    artificialRuns: nonNegativeIntegerSchema,
    longestArtificialRunEdges: nonNegativeIntegerSchema,
    worstRuns: z.array(borderRunSchema).max(3),
  })
  .strict();
const borderQualitySummarySchema = z
  .object({
    inputs: z
      .object({
        heights: z.boolean(),
        rivers: z.boolean(),
        terrain: z.boolean(),
        extra: z.boolean(),
      })
      .strict(),
    skippedInputs: z
      .array(z.object({ input: z.string().max(32), reason: z.string().max(256) }).strict())
      .max(8),
    scopePixels: nonNegativeIntegerSchema
      .optional()
      .describe('Pixels inside qualityScope; absent when the whole map was measured.'),
    layers: z.array(borderLayerSummarySchema).max(8),
  })
  .strict();
const naturalLandKindSchema = z.enum(NATURAL_LAND_KINDS);
const naturalLandsSummarySchema = z
  .object({
    count: nonNegativeIntegerSchema,
    landProvinces: nonNegativeIntegerSchema,
    counts: z.record(naturalLandKindSchema, nonNegativeIntegerSchema),
    inputs: z.object({ heights: z.boolean(), rivers: z.boolean() }).strict(),
    skippedInputs: z
      .array(z.object({ input: z.string().max(32), reason: z.string().max(256) }).strict())
      .max(8),
    undersized: nonNegativeIntegerSchema,
    lands: z
      .array(
        z
          .object({
            id: z.string().max(16),
            kind: naturalLandKindSchema,
            provinces: nonNegativeIntegerSchema,
            coast: z.boolean(),
          })
          .strict(),
      )
      .max(NATURAL_LANDS_INLINE_LIMIT),
    truncated: z.boolean(),
  })
  .strict();
const mapWorkspaceInspectDataSchema = z
  .object({
    revision: sha256Schema,
    sharedRevision: sha256Schema,
    width: nonNegativeIntegerSchema.nullable(),
    height: nonNegativeIntegerSchema.nullable(),
    definitions: nonNegativeIntegerSchema,
    states: nonNegativeIntegerSchema,
    regions: nonNegativeIntegerSchema,
    ports: nonNegativeIntegerSchema,
    inspectedProvinceCount: nonNegativeIntegerSchema,
    inspectedStateCount: nonNegativeIntegerSchema,
    inspectedRegionCount: nonNegativeIntegerSchema,
    allocationCount: nonNegativeIntegerSchema,
    queryMatchCount: nonNegativeIntegerSchema,
    coordinateMatchCount: nonNegativeIntegerSchema,
    overviewRendered: z.boolean(),
    provinceGeometryCount: nonNegativeIntegerSchema,
    provinceGeometryPixelCount: nonNegativeIntegerSchema,
    provinceGeometryRowRunCount: nonNegativeIntegerSchema,
    lookupOnly: z.boolean().optional(),
    /** The first 20 query matches, best first; the full list is in the linked artifact. */
    matches: z
      .array(
        z
          .object({
            kind: z.enum(['province', 'state', 'strategic-region']),
            id: nonNegativeIntegerSchema,
            key: z.string(),
            name: z.string(),
          })
          .strict(),
      )
      .max(20)
      .optional(),
    /** What each requested coordinate falls in (the first 20). */
    coordinateMatches: z
      .array(
        z
          .object({
            provinceId: nonNegativeIntegerSchema.nullable(),
            stateIds: z.array(nonNegativeIntegerSchema).max(16),
            regionIds: z.array(nonNegativeIntegerSchema).max(16),
          })
          .strict(),
      )
      .max(20)
      .optional(),
    unknownProvinceIds: z.array(nonNegativeIntegerSchema).max(512),
    missingGeometryProvinceIds: z.array(nonNegativeIntegerSchema).max(512),
    scriptReferences: z
      .object({ references: nonNegativeIntegerSchema, missing: nonNegativeIntegerSchema })
      .strict()
      .optional(),
    quality: borderQualitySummarySchema.optional(),
    lands: naturalLandsSummarySchema.optional(),
    baselineFingerprint: sha256Schema.optional(),
  })
  .strict();
const mapRenderDataSchema = z
  .object({
    revision: sha256Schema,
    width: nonNegativeIntegerSchema,
    height: nonNegativeIntegerSchema,
    hashes: bitmapRenderHashesSchema,
    offlineRepresentation: z.literal(true),
    tile: z
      .object({
        x: nonNegativeIntegerSchema,
        y: nonNegativeIntegerSchema,
        width: nonNegativeIntegerSchema,
        height: nonNegativeIntegerSchema,
      })
      .strict()
      .optional(),
    look: z
      .object({
        mode: z.enum(['terrain', 'political']),
        scale: z.number().positive(),
        notDrawn: z.array(z.string().max(256)).max(32),
        missing: z.array(z.string().max(512)).max(32),
        files: z.array(z.string().max(512)).max(64),
      })
      .strict()
      .optional(),
  })
  .strict();
const mapInspectOutputSchema = strictOperationResultSchema(
  z.union([mapWorkspaceInspectDataSchema, mapRenderDataSchema]),
);
const worldOutputsSchema = z
  .object({
    operationId: z.string().max(256),
    written: nonNegativeIntegerSchema,
    retired: nonNegativeIntegerSchema,
    released: nonNegativeIntegerSchema,
    retiredFiles: z.array(z.string()),
    releasedFiles: z.array(z.string()),
    truncated: z.boolean(),
  })
  .strict();
const worldRealmsSchema = z
  .object({
    operationId: z.string().max(256),
    countries: z.array(z.record(z.string(), z.unknown())).max(100),
    countryCount: nonNegativeIntegerSchema,
    unownedStates: z.array(z.unknown()),
    unownedStateCount: nonNegativeIntegerSchema,
  })
  .strict();
const changedSummarySchema = z
  .object({
    total: nonNegativeIntegerSchema,
    created: nonNegativeIntegerSchema,
    removed: nonNegativeIntegerSchema,
    modified: nonNegativeIntegerSchema,
    folders: z.array(
      z
        .object({
          folder: z.string(),
          created: nonNegativeIntegerSchema,
          removed: nonNegativeIntegerSchema,
          modified: nonNegativeIntegerSchema,
        })
        .strict(),
    ),
    omittedFolders: nonNegativeIntegerSchema,
  })
  .strict();
const statedBaselineSchema = z
  .object({
    stated: sha256Schema,
    matched: z.boolean(),
    accepted: nonNegativeIntegerSchema,
    insideFootprint: nonNegativeIntegerSchema,
  })
  .strict();
const mapPlanOutputSchema = strictOperationResultSchema(
  z
    .object({
      execution: z.enum(['applied', 'blocked', 'unchanged', 'preview']),
      allocations: z.array(allocationEvidenceSchema).max(100),
      operationBlockers: z.array(operationBlockerDataSchema).max(100),
      expectedChangedBounds: changedBoundsSchema.nullable(),
      changedProvinceIds: z.array(nonNegativeIntegerSchema).max(256),
      changedProvinceCount: nonNegativeIntegerSchema,
      semanticDiff: mapSemanticDiffSchema,
      semanticDiffCounts: z.record(z.string().max(256), nonNegativeIntegerSchema),
      semanticDiffTruncated: z.boolean(),
      fileCount: nonNegativeIntegerSchema,
      artifactCount: nonNegativeIntegerSchema,
      changedSummary: changedSummarySchema.optional(),
      baseline: statedBaselineSchema.optional(),
      territory: z.array(z.record(z.string(), z.unknown())).optional(),
      outputs: z.array(worldOutputsSchema).max(16).optional(),
      realms: z.array(worldRealmsSchema).max(16).optional(),
      geography: z
        .array(
          z
            .object({
              operationId: z.string().min(1).max(256),
              modelHash: sha256Schema,
              valid: z.boolean(),
              source: z.enum(['inline', 'file']),
              sourceSha256: sha256Schema,
              width: nonNegativeIntegerSchema,
              height: nonNegativeIntegerSchema,
              featureCount: nonNegativeIntegerSchema,
              pointCount: nonNegativeIntegerSchema,
              counts: z.record(z.string().max(32), nonNegativeIntegerSchema),
              errorCount: nonNegativeIntegerSchema,
              warningCount: nonNegativeIntegerSchema,
              synthesis: z
                .enum(['available', 'unavailable'])
                .describe(
                  'available: a request without preview builds relief, rivers and lakes from the model; unavailable: the model declares parts the synthesis cannot use yet (see unsupported) and such a request is blocked',
                ),
              unsupported: z.array(z.string().max(128)).max(16),
            })
            .strict(),
        )
        .max(16)
        .optional(),
      preview: z
        .object({
          offlineRepresentation: z.literal(true),
          width: nonNegativeIntegerSchema,
          height: nonNegativeIntegerSchema,
          provinces: nonNegativeIntegerSchema,
          states: nonNegativeIntegerSchema,
          regions: nonNegativeIntegerSchema,
          countries: nonNegativeIntegerSchema,
          warningCount: nonNegativeIntegerSchema,
        })
        .strict()
        .optional(),
    })
    .strict(),
);

const artifactProducing = {
  readOnlyHint: false,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: false,
} as const;

export const mapTaskTools = [
  {
    name: 'hoi4.map_inspect',
    title: 'Explore and preview the map',
    description:
      'Explore and preview the map. Find provinces, states and regions by name, ID or coordinates, inspect map problems and script references, or render a layer, tile or area. Use lookupOnly for a quick lookup and references:true for script references. Example: {"query":"Brandenburg","lookupOnly":true}. Returns counts, matches and a scaled picture inline; PNG, HTML and the catalog are artifacts.',
    inputSchema: mapInspectRequestSchema,
    outputSchema: mapInspectOutputSchema,
    annotations: artifactProducing,
  },
  {
    name: 'hoi4.map_rewrite',
    title: 'Build a world or edit the map',
    description:
      'Build a world from a reference image or geography model (geography, geographyPath), add an island to the map (add_landmass), or edit provinces, states, regions and supply. Example: {"preview":true,"operations":[{"kind":"create_world","reference":{"imagePath":"references/world.png"}}]}. Preview first to check coastlines, terrain, countries or a model overlay and report; omit preview to write the map and start scenario (biome or climate models are blocked for now). Returns counts, diagnostics, linked PNGs.',
    inputSchema: mapRewriteRequestSchema,
    outputSchema: mapPlanOutputSchema,
    annotations: {
      readOnlyHint: false,
      destructiveHint: true,
      idempotentHint: false,
      openWorldHint: false,
    },
  },
] satisfies readonly TaskToolDefinition[];

export function registerMapTools(
  server: McpServer,
  _engine: CoreEngine,
  _context: ServerContext,
): void {
  registerLegacyTaskTools(server, mapTaskTools);
}
