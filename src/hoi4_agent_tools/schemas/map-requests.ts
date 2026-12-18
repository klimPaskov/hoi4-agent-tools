import { z } from 'zod/v4';
import { MAP_BASELINE_FINGERPRINT_PATTERN } from '../map/baseline.js';
import { MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT } from '../map/limits.js';
import { backgroundRequestKeySchema, workspaceIdSchema } from './common.js';
import {
  borderQualityScopeSchema,
  mapAllocationRequestSchema,
  mapOperationSchema,
  naturalLandOptionsSchema,
} from './map.js';

function compact<T extends z.ZodType>(schema: T, description: string): z.ZodPipe<z.ZodUnknown, T> {
  return z.unknown().describe(description).pipe(schema);
}

const compactMapOperationSchema = compact(mapOperationSchema, 'Complete map operation.');

export const mapLayerSchema = z.enum([
  'province',
  'state',
  'strategic-region',
  'terrain',
  'continent',
  'owner',
  'controller',
  'cores',
  'claims',
  'coast',
  'look',
]);

export const mapOverlaySchema = z.enum([
  'coastlines',
  'ports',
  'victory-points',
  'resources',
  'state-buildings',
  'province-buildings',
  'supply-nodes',
  'railways',
  'adjacencies',
  'building-positions',
  'unit-positions',
  'weather-positions',
  'border-quality',
]);

/** Options of the `look` layer: the map drawn the way the game draws it. */
export const mapLookOptionsSchema = z
  .object({
    width: z
      .number()
      .int()
      .min(256)
      .max(4096)
      .optional()
      .describe(
        'Output width in pixels (default 1920); the box is scaled to it, so it sets the zoom.',
      ),
    mode: z
      .enum(['terrain', 'political'])
      .optional()
      .describe(
        'terrain (default) draws the ground only; political also tints each owner like the game.',
      ),
    snow: z
      .number()
      .min(0)
      .max(1)
      .optional()
      .describe(
        'Snow cover from 0 (none, default) to 1, as the game shows in winter. The game takes it from the weather and the season, which a mod file does not hold.',
      ),
  })
  .strict();

const mapTileSchema = z
  .object({
    x: z.number().int().min(0),
    y: z.number().int().min(0),
    width: z.number().int().min(1).max(2_048),
    height: z.number().int().min(1).max(2_048),
  })
  .strict();

const mapAreaSchema = z
  .object({
    provinceIds: z.array(z.number().int().nonnegative()).max(256).optional(),
    stateIds: z.array(z.number().int().nonnegative()).max(64).optional(),
    regionIds: z.array(z.number().int().nonnegative()).max(64).optional(),
    padding: z.number().int().min(0).max(256).optional(),
  })
  .strict()
  .refine(
    ({ provinceIds, stateIds, regionIds }) =>
      (provinceIds?.length ?? 0) + (stateIds?.length ?? 0) + (regionIds?.length ?? 0) > 0,
    'Map area requires at least one province, state, or region ID',
  );

/** Fields that select a rendered map view instead of validation and lookups. */
export const MAP_VIEW_FIELDS = ['layer', 'overlays', 'scale', 'tile', 'area', 'look'] as const;
const MAP_LOOKUP_FIELDS = [
  'provinceIds',
  'stateIds',
  'regionIds',
  'query',
  'coordinates',
  'allocationRequests',
] as const;

export const mapInspectRequestSchema = z
  .object({
    workspaceId: workspaceIdSchema,
    provinceIds: z
      .array(z.number().int().min(0))
      .max(MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT)
      .default([])
      .describe(`Export row runs for up to ${MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT} province IDs`),
    stateIds: z.array(z.number().int().positive()).max(1_000).default([]),
    regionIds: z.array(z.number().int().positive()).max(1_000).default([]),
    query: z.string().max(256).optional(),
    queryLimit: z.number().int().min(1).max(1_000).default(100),
    coordinates: z
      .array(
        z.discriminatedUnion('kind', [
          z
            .object({
              kind: z.literal('pixel'),
              x: z.number().int().min(0),
              y: z.number().int().min(0),
            })
            .strict(),
          z
            .object({
              kind: z.literal('map'),
              x: z.number(),
              z: z.number(),
            })
            .strict(),
        ]),
      )
      .max(100)
      .default([]),
    lookupOnly: z.boolean().default(false),
    includeOverview: z.boolean().default(true),
    allocationRequests: z.array(mapAllocationRequestSchema).max(100).default([]),
    references: z
      .boolean()
      .default(false)
      .describe(
        'Also check events, focuses, decisions, history and AI areas for states, provinces and regions the map lacks, and state tags without a country.',
      ),
    quality: z
      .boolean()
      .default(false)
      .describe(
        'Also measure how well province, state, region and country borders follow rivers, slopes, lake shores and terrain changes: enrichment over chance, the natural share of border length, straightness, and the worst artificial runs. Reads the height, river and terrain bitmaps; full inspection only.',
      ),
    lands: z
      .boolean()
      .default(false)
      .describe('Also cut land into natural lands along rivers, crests, terrain edges and basins.'),
    landOptions: naturalLandOptionsSchema
      .optional()
      .describe('Natural lands thresholds (docs/map.md); needs lands.'),
    qualityScope: borderQualityScopeSchema.optional().describe('With quality: measure one region.'),
    layer: mapLayerSchema
      .optional()
      .describe('Render this base layer; combine with overlays, tile or area.'),
    overlays: z
      .array(mapOverlaySchema)
      .max(12)
      .optional()
      .describe(
        'Render these overlays on the base layer. border-quality colours state borders by whether they follow a natural feature and highlights the worst artificial runs.',
      ),
    scale: z.number().int().min(1).max(16).optional(),
    tile: mapTileSchema.optional().describe('Render one top-left bitmap area.'),
    area: mapAreaSchema
      .optional()
      .describe('Render the bounding area of these provinces, states or regions.'),
    look: mapLookOptionsSchema
      .optional()
      .describe(
        'Options of layer "look", which draws the area as the game draws it (ground textures, relief, water, borders, rivers) from the mod files with the game as fallback. The result lists what it does not draw.',
      ),
  })
  .strict()
  .superRefine((value, context) => {
    if (value.look !== undefined && value.layer !== 'look')
      context.addIssue({
        code: 'custom',
        path: ['look'],
        message: 'look options belong to layer "look"',
      });
    if (value.tile !== undefined && value.area !== undefined)
      context.addIssue({
        code: 'custom',
        path: ['area'],
        message: 'Choose tile or area, not both',
      });
    const viewRequested = MAP_VIEW_FIELDS.some((field) => value[field] !== undefined);
    if (value.qualityScope !== undefined && !value.quality)
      context.addIssue({
        code: 'custom',
        path: ['qualityScope'],
        message: 'qualityScope limits the quality measurement; set quality: true',
      });
    if (value.quality && (viewRequested || value.lookupOnly))
      context.addIssue({
        code: 'custom',
        path: ['quality'],
        message: viewRequested
          ? 'quality belongs to full inspection; request the border-quality overlay for a rendered view'
          : 'quality needs full inspection; remove lookupOnly',
      });
    if (value.lands && (viewRequested || value.lookupOnly))
      context.addIssue({
        code: 'custom',
        path: ['lands'],
        message: viewRequested
          ? 'lands belongs to full inspection; request a rendered view in a separate call'
          : 'lands needs full inspection; remove lookupOnly',
      });
    if (value.landOptions !== undefined && !value.lands)
      context.addIssue({
        code: 'custom',
        path: ['landOptions'],
        message: 'landOptions needs lands: true',
      });
    if (!viewRequested) return;
    for (const field of MAP_LOOKUP_FIELDS) {
      const fieldValue = value[field];
      if (fieldValue !== undefined && !(Array.isArray(fieldValue) && fieldValue.length === 0))
        context.addIssue({
          code: 'custom',
          path: [field],
          message: `${field} is a lookup; request a rendered view (layer, overlays, tile, area, scale) in a separate call`,
        });
    }
  });

/** Internal render request derived from a map inspection that names a view. */
export const mapRenderRequestSchema = z
  .object({
    workspaceId: workspaceIdSchema,
    layer: mapLayerSchema.optional(),
    overlays: z.array(mapOverlaySchema).max(12).optional(),
    scale: z.number().int().min(1).max(16).optional(),
    tile: mapTileSchema.optional(),
    area: mapAreaSchema.optional(),
    look: mapLookOptionsSchema.optional(),
  })
  .strict()
  .refine(
    ({ tile, area }) => tile === undefined || area === undefined,
    'Choose tile or area, not both',
  );

export const mapRewriteRequestSchema = z
  .object({
    workspaceId: workspaceIdSchema,
    operations: z.array(compactMapOperationSchema).min(1).max(100),
    preview: z
      .boolean()
      .default(false)
      .describe(
        'Return generated reference, terrain and political previews and counts without changing mod files.',
      ),
    diffScale: z.number().int().min(1).max(16).optional(),
    baselineFingerprint: z
      .string()
      .regex(MAP_BASELINE_FINGERPRINT_PATTERN)
      .optional()
      .describe(
        'Use when the map already has many validation errors (a new mod on the vanilla map): baselineFingerprint from a full hoi4.map_inspect of the untouched map. Pre-existing errors outside the write stop blocking; a changed map is refused.',
      ),
    requestKey: backgroundRequestKeySchema.optional(),
  })
  .strict();

export type MapInspectToolRequest = z.infer<typeof mapInspectRequestSchema>;
export type MapRenderToolRequest = z.infer<typeof mapRenderRequestSchema>;
export type MapRewriteToolRequest = z.infer<typeof mapRewriteRequestSchema>;
