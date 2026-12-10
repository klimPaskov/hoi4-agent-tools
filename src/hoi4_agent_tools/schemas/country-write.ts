import { z } from 'zod/v4';
import {
  backgroundRequestKeySchema,
  workspaceIdSchema,
  workspaceRelativePathSchema,
} from './common.js';

/** A token the game reads as a bare word: ids, ideologies, cultures, technologies. */
const tokenSchema = z.string().regex(/^[A-Za-z0-9_.:@-]{1,256}$/u);
/** Text written between quotes: one line without a quote. */
const quotedSchema = z
  .string()
  .min(1)
  .max(512)
  .regex(/^[^"\r\n]+$/u);
/** A localised text: one line. */
const textSchema = z
  .string()
  .min(1)
  .max(200)
  .regex(/^[^\p{Cc}\p{Zl}\p{Zp}]+$/u);
const channelSchema = z.number().int().min(0).max(255);
const rgbSchema = z.object({ r: channelSchema, g: channelSchema, b: channelSchema }).strict();

export const countryIdeologyNameSchema = z
  .object({
    ideology: tokenSchema,
    /** `<TAG>_<ideology>`. */
    name: textSchema.optional(),
    /** `<TAG>_<ideology>_ADJ`. */
    adjective: textSchema.optional(),
    /** `<TAG>_<ideology>_DEF`. */
    definition: textSchema.optional(),
  })
  .strict();

export const countryHistorySchema = z
  .object({
    /** The capital state id. Required by add. */
    capital: z.number().int().min(1).max(100_000).optional(),
    /** The order of battle file of history/units, without .txt. */
    oob: tokenSchema.optional(),
    /** add only: the starting ideas (add_ideas). */
    ideas: z.array(tokenSchema).min(1).max(50).optional(),
    researchSlots: z.number().int().min(0).max(20).optional(),
    stability: z.number().min(0).max(1).optional(),
    warSupport: z.number().min(0).max(1).optional(),
    /** set_technology, in order. Update replaces the block. */
    technology: z
      .array(z.object({ id: tokenSchema, level: z.number().int().min(0).max(10) }).strict())
      .min(1)
      .max(200)
      .optional(),
    /** set_politics. Required by add; update replaces the block. */
    politics: z
      .object({
        rulingParty: tokenSchema,
        lastElection: z
          .string()
          .regex(/^\d{1,5}\.\d{1,2}\.\d{1,2}$/u)
          .optional(),
        electionFrequency: z.number().int().min(1).max(1200).optional(),
        electionsAllowed: z.boolean().optional(),
      })
      .strict()
      .optional(),
    /** set_popularities, in order, adding up to 100. Required by add; update replaces the block. */
    popularities: z
      .array(z.object({ ideology: tokenSchema, value: z.number().int().min(0).max(100) }).strict())
      .min(1)
      .max(20)
      .optional(),
    /** recruit_character lines; update adds the missing ones and removes none. */
    recruitCharacters: z.array(tokenSchema).min(1).max(50).optional(),
  })
  .strict();

export const countryBookmarkSchema = z
  .object({
    /** The bookmark file under common/bookmarks. */
    file: workspaceRelativePathSchema.max(512),
    /** The bookmark's name key. */
    name: quotedSchema.optional(),
    /** The ideology the bookmark shows. Required to list the country. */
    ideology: tokenSchema.optional(),
    /** The localisation key of the country's bookmark text. */
    history: quotedSchema.optional(),
    /** major lists the country before "---"; minor after it, with minor = yes. */
    role: z.enum(['major', 'minor']).optional(),
    /** add only: create file as a new bookmark that starts with this country. */
    create: z
      .object({
        desc: quotedSchema,
        /** 1936.1.1.12 */
        date: z.string().regex(/^\d{1,5}\.\d{1,2}\.\d{1,2}(?:\.\d{1,2})?$/u),
        picture: quotedSchema,
        default: z.boolean().optional(),
        /** The "---" entry's text key, for the countries the list does not name. */
        otherHistory: quotedSchema.optional(),
      })
      .strict()
      .optional(),
  })
  .strict();

/**
 * Published shapes: the nested fields are named in the descriptions, which keeps the tool listing
 * inside the discovery budget. Every field is validated by the full schema behind each pipe.
 */
const compactHistorySchema = z
  .looseObject({ capital: z.number().int().optional() })
  .describe(
    'capital (state id); politics {rulingParty, lastElection?, electionFrequency?, electionsAllowed?}; popularities [{ideology, value}] summing to 100; oob; ideas (add only); researchSlots; stability and warSupport (0-1); technology [{id, level}]; recruitCharacters [id]. add needs capital, politics and popularities; update replaces only what is given.',
  )
  .transform((value): unknown => value)
  .pipe(countryHistorySchema);
const compactBookmarkSchema = z
  .looseObject({ file: z.string() })
  .describe(
    'file (common/bookmarks/*.txt); name (the bookmark name key); ideology; history (text key); role major|minor; create {desc, date 1936.1.1.12, picture, default?, otherHistory?} makes a new bookmark (add only). remove takes no bookmark: it clears the tag from every bookmark of the mod.',
  )
  .transform((value): unknown => value)
  .pipe(countryBookmarkSchema);
const compactIdeologyNamesSchema = z
  .unknown()
  .describe('[{ideology, name?, adjective?, definition?}]: <TAG>_<ideology>, _ADJ, _DEF.')
  .pipe(z.array(countryIdeologyNameSchema).min(1).max(20));

export const countryWriteRequestSchema = z
  .object({
    workspaceId: workspaceIdSchema,
    operation: z.enum(['add', 'update', 'remove']),
    /** The country tag. A new tag is an upper-case letter and two upper-case letters or digits. */
    tag: z.string().regex(/^[A-Z0-9]{3}$/u),
    /** add: the country name; it names the files and, with no localisation given, its text. */
    name: textSchema.optional(),
    /** <TAG>_ADJ; defaults to name on add. */
    adjective: textSchema.optional(),
    /** <TAG>_DEF; defaults to name on add. */
    definition: textSchema.optional(),
    /** Per-ideology names (<TAG>_<ideology>, _ADJ, _DEF). */
    ideologyNames: compactIdeologyNamesSchema.optional(),
    /** add: the mod's common/country_tags file; needed when the mod has several or none. */
    tagFile: workspaceRelativePathSchema.max(512).optional(),
    /** Both graphical cultures: gfx (…_gfx) and twoD (…_2d). Required by add. */
    graphicalCulture: z.object({ gfx: tokenSchema, twoD: tokenSchema }).strict().optional(),
    /** The map colour. Required by add. */
    color: rgbSchema.optional(),
    /** The interface colour; defaults to color on add. */
    colorUi: rgbSchema.optional(),
    history: compactHistorySchema.optional(),
    bookmark: compactBookmarkSchema.optional(),
    apply: z
      .boolean()
      .default(false)
      .describe('false returns the diff and writes nothing; true makes the same change.'),
    requestKey: backgroundRequestKeySchema.optional(),
  })
  .strict()
  .superRefine((value, context) => {
    const issue = (path: string, message: string): void =>
      context.addIssue({ code: 'custom', path: [path], message });
    if (value.operation === 'add') {
      if (value.name === undefined) issue('name', 'add needs the country name');
      if (value.graphicalCulture === undefined)
        issue('graphicalCulture', 'add needs both graphical cultures');
      if (value.color === undefined) issue('color', 'add needs the map colour');
      if (value.history === undefined) issue('history', 'add needs the history');
    }
    if (value.operation === 'remove')
      for (const field of [
        'name',
        'adjective',
        'definition',
        'ideologyNames',
        'graphicalCulture',
        'color',
        'colorUi',
        'history',
        'bookmark',
      ] as const)
        if (value[field] !== undefined) issue(field, `remove takes no ${field}`);
    if (value.operation !== 'add' && value.bookmark?.create !== undefined)
      issue('bookmark', 'only add creates a bookmark');
    if (value.operation !== 'add' && value.tagFile !== undefined)
      issue('tagFile', 'only add chooses the tag file; update and remove find it');
  });

export type CountryWriteRequest = z.infer<typeof countryWriteRequestSchema>;

const missingListSchema = z.array(z.string().max(512)).max(30);

export const countryWriteDataSchema = z
  .object({
    operation: z.enum(['add', 'update', 'remove']),
    tag: z.string().max(3),
    applied: z.boolean(),
    files: z
      .array(
        z
          .object({
            path: z.string().max(1024),
            action: z.enum(['create', 'modify', 'delete']),
            /** The unified diff of the file, cut at a line when it is long; empty for a deletion. */
            diff: z.string().max(12_000),
            diffTruncated: z.boolean(),
          })
          .strict(),
      )
      .max(16),
    /** What the country refers to and the mod does not have. The write still happens. */
    missing: z
      .object({
        flags: missingListSchema,
        localisation: missingListSchema,
        characters: missingListSchema,
        oob: missingListSchema,
      })
      .strict(),
    /** Localisation keys of the country that remove leaves in place. */
    localisationKept: missingListSchema,
  })
  .strict();

export type CountryWriteData = z.infer<typeof countryWriteDataSchema>;
