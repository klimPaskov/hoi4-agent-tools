import { z } from 'zod/v4';
import { workspaceRelativePathSchema } from './common.js';
import { geographyModelSchema, geographyPathSchema } from './geography.js';

/**
 * `add_landmass` (packet T4): one island with relief in open sea on the existing map. The engine
 * (`map.add_landmass`) plans every file; the map rewrite validates and writes them as one
 * transaction. The island always gets its own strategic region and never changes an existing
 * one (issue 223).
 */

const pixel = z.number().int().min(0).max(16_383);
const provinceId = z.number().int().min(1).max(65_535);
const countryTag = z.string().regex(/^[A-Z][A-Z0-9]{2}$/u);
const nameText = z.string().min(1).max(80);

export const addLandmassOperationSchema = z
  .object({
    id: z.string().min(1).max(256),
    summary: z.string().max(1000).optional(),
    kind: z.literal('add_landmass'),
    geography: geographyModelSchema
      .optional()
      .describe(
        'Geography model version 1 on the map frame (0..1 of provinces.bmp): exactly one land, the island, plus its ranges, passes, volcanoes, plateaus, rivers and lakes. Seas, regions, biomes, climate, straits, sites, roads and places are refused (MAP_LANDMASS_UNREPRESENTABLE). With maskImage, declare no land. Give exactly one of geography and geographyPath.',
      ),
    geographyPath: geographyPathSchema
      .optional()
      .describe(
        'Workspace-relative .json geography model; give exactly one of geography and geographyPath.',
      ),
    maskImage: z
      .object({
        path: workspaceRelativePathSchema.describe(
          'Workspace-relative PNG, TGA, DDS or BMP: every pixel that is neither black nor fully transparent is land.',
        ),
        x: pixel.describe('Map pixel of the image left edge.'),
        y: pixel.describe('Map pixel of the image top edge.'),
      })
      .strict()
      .optional()
      .describe('A drawn island outline instead of the geography land polygon.'),
    seed: z.number().int().min(0).max(2_147_483_647).default(1),
    relief: z
      .object({
        scale: z.enum(['vanilla', 'low', 'dramatic']).optional(),
        detail: z.number().min(0).max(1).optional(),
      })
      .strict()
      .optional(),
    rivers: z
      .object({
        density: z.number().min(0).max(0.04).optional(),
        count: z.number().int().min(0).max(500).optional(),
      })
      .strict()
      .optional(),
    provinces: z
      .object({
        landProvincePixels: z
          .number()
          .min(20)
          .max(1_000_000)
          .optional()
          .describe(
            'Target land province size in pixels; default the mean land province of the map.',
          ),
      })
      .strict()
      .optional(),
    continent: z
      .string()
      .min(1)
      .max(128)
      .optional()
      .describe(
        'Continent from continent.txt; default the continent of the nearest land province.',
      ),
    states: z
      .object({
        provincesPerState: z.number().int().min(1).max(500).optional(),
        owner: countryTag.optional().describe('Owner and core holder; the tag must exist.'),
        category: z.string().min(1).max(128).optional(),
        manpower: z.number().min(0).max(1e9).optional(),
        buildings: z.record(z.string().min(1).max(128), z.number().min(0).max(1e6)).optional(),
        capitalVictoryPoints: z.number().min(0).max(1000).optional(),
        names: z
          .array(nameText)
          .max(1000)
          .optional()
          .describe('English state names in state order; default the region name, numbered.'),
      })
      .strict()
      .default({}),
    region: z
      .object({
        name: nameText.optional().describe('English region name; default Island.'),
        weatherFromRegion: z.number().int().min(1).optional(),
      })
      .strict()
      .default({}),
    supply: z
      .object({
        nodes: z.boolean().default(false),
        railways: z.boolean().default(false),
        railwayLevel: z.number().int().min(1).max(5).optional(),
      })
      .strict()
      .optional(),
    crossings: z
      .array(
        z
          .object({
            fromX: pixel,
            fromY: pixel,
            toProvince: provinceId,
            throughProvince: provinceId,
            rule: z.string().min(1).max(128).optional(),
          })
          .strict(),
      )
      .max(100)
      .default([]),
    look: z.enum(['vanilla-temperate', 'fertile', 'arid']).optional(),
    absorbCoveredSeaProvinces: z
      .boolean()
      .optional()
      .describe(
        'Opt-in, off by default. A sea province the island covers whole becomes one of its land provinces, keeping its id and colour, in the island’s new strategic region; its old region file loses that id. Refused when anything uses it as sea (adjacencies, supply nodes, railways, naval building positions, states, fleets or other script references: MAP_LANDMASS_SEA_REFERENCED, each listed), when its old region would be empty (MAP_LANDMASS_REGION_EMPTY) or split (MAP_LANDMASS_REGION_SPLIT). Without it, a covered sea province is refused (MAP_LANDMASS_SEA_SPLIT).',
      ),
    localisation: z
      .object({
        file: z
          .string()
          .min(1)
          .max(1000)
          .optional()
          .describe(
            'English localisation file for the state, victory point and region names (STATE_<id>, VICTORY_POINTS_<province>, STRATEGICREGION_<id>); default localisation/english/map_landmass_<id>_l_english.yml.',
          ),
      })
      .strict()
      .optional(),
  })
  .strict()
  .refine((value) => (value.geography === undefined) !== (value.geographyPath === undefined), {
    message: 'Give exactly one of geography and geographyPath',
  });

export type AddLandmassOperationInput = z.input<typeof addLandmassOperationSchema>;
export type AddLandmassOperation = z.output<typeof addLandmassOperationSchema>;
