import { z } from 'zod/v4';
import {
  backgroundRequestKeySchema,
  workspaceIdSchema,
  workspaceRelativePathSchema,
} from './common.js';

/** Listed as a short description and checked in full by the schema it pipes into (the gui-requests.ts pattern). */
function compact<T extends z.ZodType>(schema: T, description: string): z.ZodPipe<z.ZodUnknown, T> {
  return z.unknown().describe(description).pipe(schema);
}

const identifier = z.string().regex(/^[A-Za-z_][A-Za-z0-9_.-]{0,255}$/u);
const tag = z.string().regex(/^[A-Z][A-Z0-9]{2}$/u);
const name = z.string().min(1).max(128);

const slotSchema = z
  .object({
    /** The sub-unit id, such as infantry or engineer. */
    unit: identifier,
    x: z.number().int().min(0).max(63),
    y: z.number().int().min(0).max(63),
  })
  .strict();

export const oobTemplateSchema = z
  .object({
    name,
    divisionNamesGroup: identifier.optional(),
    /** The regiments with their slots in the designer grid. At least one. */
    regiments: z.array(slotSchema).min(1).max(100),
    /** The support companies with their slots. */
    support: z.array(slotSchema).max(50).optional(),
  })
  .strict();

const equipmentSchema = z
  .object({
    equipment: identifier,
    owner: tag,
    amount: z.number().int().min(1).max(1_000_000),
    versionName: name.optional(),
  })
  .strict();

const factor = z.number().min(0).max(1);

export const oobDivisionSchema = z
  .object({
    /** The name of a division template of this file or of the country's other oob files. */
    template: name,
    /** A land province. */
    location: z.number().int().min(1).max(1_000_000),
    nameOrder: z.number().int().min(1).max(100_000).optional(),
    startExperienceFactor: factor.optional(),
    startEquipmentFactor: factor.optional(),
    forceEquipmentVariants: z.array(equipmentSchema).max(50).optional(),
  })
  .strict();

const shipSchema = z
  .object({
    name,
    /** The ship's sub-unit, such as destroyer. */
    definition: identifier,
    /** The hull equipment and its owner. */
    equipment: z.array(equipmentSchema).max(10).optional(),
    prideOfTheFleet: z.boolean().optional(),
  })
  .strict();

export const oobFleetSchema = z
  .object({
    name,
    /** A coastal land province. */
    navalBase: z.number().int().min(1).max(1_000_000),
    taskForces: z
      .array(
        z
          .object({
            name,
            /** A sea province or a coastal land province. */
            location: z.number().int().min(1).max(1_000_000),
            ships: z.array(shipSchema).max(200).optional(),
          })
          .strict(),
      )
      .max(50)
      .optional(),
  })
  .strict();

export const oobAirWingsSchema = z
  .object({
    /** A state id, or the name of a carrier ship written as one word. */
    location: z.string().regex(/^(?:[0-9]{1,6}|[A-Za-z_][A-Za-z0-9_.-]{0,255})$/u),
    equipment: z.array(equipmentSchema).min(1).max(50),
  })
  .strict();

export const oobWriteRequestSchema = z
  .object({
    workspaceId: workspaceIdSchema,
    operation: z.enum(['add', 'replace', 'remove']),
    kind: z.enum(['division_template', 'division', 'fleet', 'air_wings']),
    /** The history/units file. Omit it for replace and remove when one file holds the block. */
    file: workspaceRelativePathSchema.max(512).optional(),
    /** add only: create the file named by file when the mod has none. */
    createFile: z.boolean().optional(),
    /** The country tag. Needed by wireOob, and it makes the country's other oob files count for template checks. */
    country: tag.optional(),
    /** add only: also set the oob line of the country's history file to this file, creating nothing else. Needs country. */
    wireOob: z.boolean().optional(),
    /** replace and remove of a template, fleet or air wings: its name or key. Defaults to the name of the block given. */
    target: z.string().min(1).max(256).optional(),
    /** replace and remove of a division: its template, province and, when needed, name order. */
    select: z
      .object({
        template: name,
        location: z.number().int().min(1).max(1_000_000),
        nameOrder: z.number().int().min(1).max(100_000).optional(),
      })
      .strict()
      .optional(),
    template: compact(
      oobTemplateSchema,
      'division_template: {name, divisionNamesGroup?, regiments:[{unit,x,y}], support?:[{unit,x,y}]}.',
    ).optional(),
    division: compact(
      oobDivisionSchema,
      'division: {template, location (land province), nameOrder?, startExperienceFactor?, startEquipmentFactor? (0-1), forceEquipmentVariants?:[{equipment,owner,amount,versionName?}]}.',
    ).optional(),
    fleet: compact(
      oobFleetSchema,
      'fleet: {name, navalBase, taskForces?:[{name, location, ships?:[{name, definition, equipment?:[{equipment,owner,amount,versionName?}], prideOfTheFleet?}]}]}.',
    ).optional(),
    airWings: compact(
      oobAirWingsSchema,
      'air_wings: {location (state id or carrier name), equipment:[{equipment,owner,amount,versionName?}]}.',
    ).optional(),
    apply: z
      .boolean()
      .default(false)
      .describe('false returns the diff and writes nothing; true makes the same change.'),
    requestKey: backgroundRequestKeySchema.optional(),
  })
  .strict();

export type OobWriteRequest = z.infer<typeof oobWriteRequestSchema>;

const warning = z.object({ code: z.string().max(128), message: z.string().max(1000) }).strict();

export const oobWriteDataSchema = z
  .object({
    operation: z.enum(['add', 'replace', 'remove']),
    kind: z.enum(['division_template', 'division', 'fleet', 'air_wings']),
    id: z.string().max(512),
    path: z.string().max(1024),
    applied: z.boolean(),
    /** The unified diff of the file, cut at a line when it is long. */
    diff: z.string().max(12_000),
    diffTruncated: z.boolean(),
    /** The other blocks of the file, checked to be byte for byte as they were. */
    untouchedDefinitions: z.number().int().min(0),
    /** The template's size from the sub-unit definitions: combat width counts the regiments only. */
    template: z
      .object({
        regiments: z.number().int().min(0),
        support: z.number().int().min(0),
        combatWidth: z.number(),
        columns: z.number().int().min(0),
      })
      .strict()
      .nullable(),
    /** The country history change made by wireOob. */
    wired: z
      .object({
        path: z.string().max(1024),
        previousOob: z.string().max(512).nullable(),
        diff: z.string().max(4000),
      })
      .strict()
      .nullable(),
    warnings: z.array(warning).max(50),
  })
  .strict();

export type OobWriteData = z.infer<typeof oobWriteDataSchema>;
