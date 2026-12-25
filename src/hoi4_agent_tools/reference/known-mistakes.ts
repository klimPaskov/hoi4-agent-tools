import { z } from 'zod/v4';
import rulesFile from './known-mistakes.json' with { type: 'json' };

/**
 * Known mistakes: a reviewed, source-cited list of script errors that the game accepts silently
 * or reports with an unhelpful message. The list ships with the server as `known-mistakes.json`;
 * it is changed only by reviewed edits to that file, never at run time. The detector of each rule
 * is in `engine/crates/health/src/known_mistakes.rs`, which reads the same file; a rule that no
 * longer applies stays in it as `resolved` with the reason, so the history is kept.
 */

const sourceSchema = z
  .object({
    kind: z.enum(['wiki', 'game_doc']),
    page: z.string().min(1),
    heading: z.string().min(1),
    item: z.string().min(1),
  })
  .strict();

const ruleSchema = z
  .object({
    id: z.string().regex(/^[a-z][a-z0-9_]{2,63}$/u),
    status: z.enum(['active', 'resolved']),
    severity: z.enum(['error', 'warning']),
    surfaces: z
      .array(
        z.enum([
          'event',
          'decision',
          'idea',
          'focus',
          'technology',
          'gui',
          'map',
          'localisation',
          'ai',
        ]),
      )
      .min(1),
    title: z.string().min(1).max(120),
    mistake: z.string().min(1).max(300),
    symptom: z.string().min(1).max(400),
    fix: z.string().min(1).max(300),
    sources: z.array(sourceSchema).min(1),
    /** A regular expression for the game's own log message about the mistake. */
    logPattern: z.string().min(1).max(200).optional(),
    /** Required when `status` is `resolved`: why the rule no longer applies. */
    resolution: z
      .object({ date: z.string().regex(/^\d{4}-\d{2}-\d{2}$/u), note: z.string().min(1).max(300) })
      .strict()
      .optional(),
  })
  .strict()
  .superRefine((rule, context) => {
    if ((rule.status === 'resolved') !== (rule.resolution !== undefined))
      context.addIssue({
        code: 'custom',
        path: ['resolution'],
        message: 'A resolved rule needs a resolution; an active rule must not have one',
      });
  });

const rulesSchema = z
  .object({
    version: z.literal(1),
    reviewed: z.string().regex(/^\d{4}-\d{2}-\d{2}$/u),
    rules: z.array(ruleSchema).min(1),
  })
  .strict();

export type KnownMistakeRule = z.infer<typeof ruleSchema>;
export type KnownMistakeSurface = KnownMistakeRule['surfaces'][number];

/** The reviewed rule list, validated once; a malformed file fails when the server loads. */
export const knownMistakeRules: readonly KnownMistakeRule[] = rulesSchema.parse(rulesFile).rules;

/** Rules that are applied: resolved rules stay in the file as history only. */
export function activeKnownMistakes(
  surface?: string,
  rules: readonly KnownMistakeRule[] = knownMistakeRules,
): KnownMistakeRule[] {
  return rules.filter(
    (rule) =>
      rule.status === 'active' &&
      (surface === undefined || surface === 'general' || rule.surfaces.some((s) => s === surface)),
  );
}
