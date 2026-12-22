import { z } from 'zod/v4';
import type { AssignmentNode, BlockNode } from '../core/source/index.js';
import rulesFile from './known-mistakes.json' with { type: 'json' };
import type { PlayerTextFinding } from './player-text.js';

/**
 * Known mistakes: a reviewed, source-cited list of script errors that the game accepts silently
 * or reports with an unhelpful message. The list ships with the server as `known-mistakes.json`;
 * it is changed only by reviewed edits to that file, never at run time. Each active rule has a
 * detector below that flags the mistake in a checked file, and a rule that no longer applies
 * stays in the file as `resolved` with the reason, so the history is kept and it is no longer
 * applied.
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

/** The rule whose logged message `message` is, so a log entry can name its documented fix. */
export function knownMistakeForLogMessage(
  message: string,
  rules: readonly KnownMistakeRule[] = knownMistakeRules,
): KnownMistakeRule | undefined {
  return activeKnownMistakes(undefined, rules).find(
    (rule) => rule.logPattern !== undefined && new RegExp(rule.logPattern, 'iu').test(message),
  );
}

/** What a detector may read besides the checked file. */
export interface KnownMistakeContext {
  /** Every namespace declared with `add_namespace` in any active events file. */
  eventNamespaces?: ReadonlySet<string>;
  /** Names of the scripted effects and triggers the mod (or a dependency) defines, never the game's. */
  modScriptedHelpers?: ReadonlySet<string>;
}

type Detector = (
  document: { root: BlockNode },
  family: string,
  context: KnownMistakeContext,
) => Array<{ node: AssignmentNode; message?: string }>;

function assignmentsOf(block: BlockNode): AssignmentNode[] {
  return block.entries.filter((entry): entry is AssignmentNode => entry.type === 'assignment');
}

function field(block: BlockNode, key: string): AssignmentNode | undefined {
  return assignmentsOf(block).find((entry) => entry.key.value === key);
}

function scalarField(block: BlockNode, key: string): string | undefined {
  const entry = field(block, key);
  return entry?.value.type === 'scalar' ? entry.value.value : undefined;
}

const eventKeys = new Set([
  'country_event',
  'news_event',
  'state_event',
  'unit_leader_event',
  'operative_leader_event',
]);

/** The event definitions of a file: the assignment, its block and its id. */
function eventsOf(document: {
  root: BlockNode;
}): Array<{ node: AssignmentNode; body: BlockNode; id: string | undefined }> {
  const events: Array<{ node: AssignmentNode; body: BlockNode; id: string | undefined }> = [];
  for (const node of assignmentsOf(document.root))
    if (eventKeys.has(node.key.value) && node.value.type === 'block')
      events.push({ node, body: node.value, id: scalarField(node.value, 'id') });
  return events;
}

/** `days` of a `mean_time_to_happen` block when it is a plain number. */
function baseMeanDays(timer: AssignmentNode): number | undefined {
  if (timer.value.type !== 'block') return undefined;
  const days = scalarField(timer.value, 'days');
  const months = scalarField(timer.value, 'months');
  const years = scalarField(timer.value, 'years');
  const unit = (value: string | undefined, factor: number): number | undefined =>
    value === undefined ? 0 : /^-?\d+(?:\.\d+)?$/u.test(value) ? Number(value) * factor : undefined;
  const parts = [unit(days, 1), unit(months, 30), unit(years, 365)];
  let total = 0;
  for (const part of parts) {
    if (part === undefined) return undefined;
    total += part;
  }
  return total;
}

/** Days from a `Y.M.D` or `Y.M.D.H` date, ignoring leap days as the game does. */
function dayNumber(date: string): number | undefined {
  const match = /^(\d{1,4})\.(\d{1,2})\.(\d{1,2})(?:\.\d{1,2})?$/u.exec(date);
  if (match === null) return undefined;
  const monthDays = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
  const [year, month, day] = [Number(match[1]), Number(match[2]), Number(match[3])];
  if (month < 1 || month > 12) return undefined;
  return year * 365 + monthDays[month - 1]! + day;
}

/** Date bounds directly inside a trigger block, with `OR`/`NOT` branches left out. */
function dateBounds(trigger: BlockNode): { lower?: number; upper?: number } {
  const bounds: { lower?: number; upper?: number } = {};
  for (const entry of assignmentsOf(trigger)) {
    if (entry.key.value !== 'date' || entry.value.type !== 'scalar') continue;
    const day = dayNumber(entry.value.value);
    if (day === undefined) continue;
    if (entry.operator.text === '>' || entry.operator.text === '>=')
      bounds.lower = Math.max(bounds.lower ?? day, day);
    else if (entry.operator.text === '<' || entry.operator.text === '<=')
      bounds.upper = Math.min(bounds.upper ?? day, day);
  }
  return bounds;
}

const TRIGGER_CHECK_DAYS = 20;

const PLACEHOLDER = /\$[A-Za-z_]\w*\$/gu;

/** Every assignment below `block`, at any depth. */
function descendants(block: BlockNode): AssignmentNode[] {
  const found: AssignmentNode[] = [];
  for (const entry of block.entries) {
    if (entry.type === 'assignment') {
      found.push(entry);
      if (entry.value.type === 'block') found.push(...descendants(entry.value));
    } else if (entry.type === 'block') found.push(...descendants(entry));
  }
  return found;
}

/** Unquoted `$NAME$` placeholders in a definition's keys and values (quoted text is localisation). */
function placeholdersOf(definition: AssignmentNode): string[] {
  const names = new Set<string>();
  const scan = (node: { value: string; quoted: boolean }): void => {
    if (!node.quoted) for (const match of node.value.matchAll(PLACEHOLDER)) names.add(match[0]);
  };
  const nodes = [
    definition,
    ...(definition.value.type === 'block' ? descendants(definition.value) : []),
  ];
  for (const node of nodes) {
    scan(node.key);
    if (node.value.type === 'scalar') scan(node.value);
  }
  return [...names];
}

/** The text of a block without its layout and comments, so two blocks can be compared. */
function normalized(block: BlockNode): string {
  return JSON.stringify(
    block.entries.map(function text(entry): unknown {
      if (entry.type === 'scalar') return [entry.value, entry.quoted];
      if (entry.type === 'block') return entry.entries.map(text);
      return [entry.key.value, entry.operator.text, text(entry.value)];
    }),
  );
}

const detectors: Readonly<Record<string, Detector>> = {
  event_triggered_only_with_mtth: (document) =>
    eventsOf(document).flatMap(({ body }) => {
      const timer = field(body, 'mean_time_to_happen');
      return timer !== undefined && scalarField(body, 'is_triggered_only') === 'yes'
        ? [{ node: timer }]
        : [];
    }),

  event_fires_every_day: (document) =>
    eventsOf(document).flatMap(({ node, body }) => {
      if (scalarField(body, 'is_triggered_only') === 'yes') return [];
      if (scalarField(body, 'fire_only_once') === 'yes') return [];
      const timer = field(body, 'mean_time_to_happen');
      if (timer === undefined) return [{ node }];
      const days = baseMeanDays(timer);
      return days !== undefined && days <= 1 ? [{ node: timer }] : [];
    }),

  news_event_not_major: (document) =>
    eventsOf(document).flatMap(({ node, body }) => {
      if (node.key.value !== 'news_event') return [];
      if (scalarField(body, 'major') !== 'yes') return [{ node }];
      const once = field(body, 'fire_only_once');
      return once !== undefined && scalarField(body, 'fire_only_once') === 'yes'
        ? [{ node: once }]
        : [];
    }),

  event_date_window_too_tight: (document) =>
    eventsOf(document).flatMap(({ body }) => {
      if (scalarField(body, 'is_triggered_only') === 'yes') return [];
      const trigger = field(body, 'trigger');
      if (trigger?.value.type !== 'block') return [];
      const { lower, upper } = dateBounds(trigger.value);
      return lower !== undefined && upper !== undefined && upper - lower < TRIGGER_CHECK_DAYS
        ? [{ node: trigger }]
        : [];
    }),

  event_namespace_missing: (document, _family, context) => {
    // Namespaces match in any letter case: vanilla 1.19.4.1 declares TAOG_news and uses
    // taog_news.1, and declares nsb_news and uses NSB_news.200.
    const declared = new Set<string>(
      [...(context.eventNamespaces ?? [])].map((namespace) => namespace.toLowerCase()),
    );
    for (const node of assignmentsOf(document.root))
      if (node.key.value === 'add_namespace' && node.value.type === 'scalar')
        declared.add(node.value.value.toLowerCase());
    return eventsOf(document).flatMap(({ body, id }) => {
      const idNode = field(body, 'id');
      const dot = id?.lastIndexOf('.') ?? -1;
      if (idNode === undefined || id === undefined || dot < 1) return [];
      const namespace = id.slice(0, dot);
      return declared.has(namespace.toLowerCase())
        ? []
        : [
            {
              node: idNode,
              message: `${id} uses namespace ${namespace}, which no events file declares with add_namespace`,
            },
          ];
    });
  },

  event_numeric_id_invalid: (document) =>
    eventsOf(document).flatMap(({ body, id }) => {
      const idNode = field(body, 'id');
      const dot = id?.lastIndexOf('.') ?? -1;
      if (idNode === undefined || id === undefined || dot < 1) return [];
      const number = id.slice(dot + 1);
      // A text suffix loads: vanilla ships BBA_italy_missiolinis.02_north and its siblings.
      if (!/^\d+$/u.test(number) || Number(number) < 100_000) return [];
      return [
        {
          node: idNode,
          message: `${id} ends in ${number}, which reaches the next namespace (the limit is 99999)`,
        },
      ];
    }),

  temp_variable_scope_prefix: (document) => {
    const temporary = new Set<string>();
    const regular = new Set<string>();
    const names: Array<{ node: AssignmentNode; token: string }> = [];
    const setters =
      /^(?:set|add_to|subtract_from|multiply|divide|modulo|round|clamp|set_to_random|clear)_(temp_)?variable$/u;
    const visit = (block: BlockNode): void => {
      for (const entry of block.entries) {
        if (entry.type === 'block') {
          visit(entry);
          continue;
        }
        if (entry.type !== 'assignment') continue;
        const setter = setters.exec(entry.key.value);
        if (setter !== null && entry.value.type === 'block')
          for (const child of assignmentsOf(entry.value)) {
            if (child.key.value === 'var' && child.value.type === 'scalar')
              (setter[1] === undefined ? regular : temporary).add(child.value.value);
            else if (
              child.key.value !== 'value' &&
              child.key.value !== 'tooltip' &&
              child.key.value !== 'min' &&
              child.key.value !== 'max' &&
              child.key.value !== 'integer'
            )
              (setter[1] === undefined ? regular : temporary).add(child.key.value);
          }
        else if (setter !== null && entry.value.type === 'scalar')
          (setter[1] === undefined ? regular : temporary).add(entry.value.value);
        if (entry.value.type === 'scalar' && entry.value.value.includes('.'))
          names.push({ node: entry, token: entry.value.value });
        if (entry.value.type === 'block') visit(entry.value);
      }
    };
    visit(document.root);
    const findings: Array<{ node: AssignmentNode; message: string }> = [];
    for (const { node, token } of names) {
      const name = token.slice(token.lastIndexOf('.') + 1);
      // `constant:category.key` reads a script constant, not a scoped variable.
      if (token.startsWith('constant:')) continue;
      if (!temporary.has(name) || regular.has(name)) continue;
      if (!/^(?:[A-Za-z_][\w]*|[a-z_]+:[\w]+)(?:\.[A-Za-z_][\w]*)+$/u.test(token)) continue;
      findings.push({
        node,
        message: `${token} reads the temporary variable ${name} through a scope; temporary variables are unscoped, so read ${name} directly`,
      });
    }
    return findings;
  },

  scripted_arguments: (document, family, context) => {
    const findings: Array<{ node: AssignmentNode; message: string }> = [];
    const definitions = family === 'scripted_effects' || family === 'scripted_triggers';
    const top = new Set<AssignmentNode>(definitions ? assignmentsOf(document.root) : []);
    for (const helper of top) {
      const names = placeholdersOf(helper);
      if (names.length > 0)
        findings.push({
          node: helper,
          message: `${helper.key.value} uses ${names.join(', ')}, but scripted effects and triggers take no arguments`,
        });
    }
    const helpers = context.modScriptedHelpers;
    if (helpers === undefined || helpers.size === 0) return findings;
    // In a decisions file each decision is defined by its name inside its category, so a decision
    // named like a scripted effect is a definition, not a call of it with a block.
    const decisionDefinitions = new Set<AssignmentNode>(
      family === 'decisions'
        ? assignmentsOf(document.root).flatMap((category) =>
            category.value.type === 'block' ? assignmentsOf(category.value) : [],
          )
        : [],
    );
    for (const call of descendants(document.root))
      if (
        !top.has(call) &&
        !decisionDefinitions.has(call) &&
        call.value.type === 'block' &&
        helpers.has(call.key.value)
      )
        findings.push({
          node: call,
          message: `${call.key.value} is called with a block, but a scripted effect or trigger takes no arguments`,
        });
    return findings;
  },

  idea_swapped_for_itself: (document) =>
    descendants(document.root).flatMap((swap) => {
      if (swap.key.value !== 'swap_ideas' || swap.value.type !== 'block') return [];
      const removed = scalarField(swap.value, 'remove_idea');
      return removed !== undefined && removed === scalarField(swap.value, 'add_idea')
        ? [{ node: swap, message: `swap_ideas replaces ${removed} with itself` }]
        : [];
    }),

  else_if_repeats_condition: (document) => {
    const findings: Array<{ node: AssignmentNode; message: string }> = [];
    const visit = (block: BlockNode): void => {
      // The limits of the running chain. Anything between two branches may change what a limit
      // reads, so only branches that follow each other directly are compared.
      let limits = new Set<string>();
      for (const entry of block.entries) {
        if (entry.type === 'block') visit(entry);
        if (entry.type !== 'assignment' || entry.value.type !== 'block') {
          limits = new Set();
          continue;
        }
        visit(entry.value);
        const key = entry.key.value.toLowerCase();
        if (key !== 'else_if') limits = new Set();
        if (key !== 'if' && key !== 'else_if') continue;
        const limit = field(entry.value, 'limit');
        if (limit?.value.type !== 'block') continue;
        const condition = normalized(limit.value);
        if (limits.has(condition))
          findings.push({
            node: limit,
            message: 'This else_if has the same limit as an earlier branch of its chain',
          });
        limits.add(condition);
      }
    };
    visit(document.root);
    return findings;
  },
};

/** The rule ids that have a detector. */
export const knownMistakeDetectorIds: readonly string[] = Object.keys(detectors);

/** The families each rule's detector runs in; others do not hold the construct. */
const ruleFamilies: Readonly<Record<string, readonly string[] | 'any'>> = {
  event_triggered_only_with_mtth: ['events'],
  event_fires_every_day: ['events'],
  news_event_not_major: ['events'],
  event_date_window_too_tight: ['events'],
  event_namespace_missing: ['events'],
  event_numeric_id_invalid: ['events'],
  temp_variable_scope_prefix: 'any',
  scripted_arguments: [
    'events',
    'decisions',
    'national_focus',
    'on_actions',
    'scripted_effects',
    'scripted_triggers',
  ],
  idea_swapped_for_itself: 'any',
  else_if_repeats_condition: 'any',
};

export interface KnownMistakeFinding extends PlayerTextFinding {
  rule: KnownMistakeRule;
}

/**
 * Flags the known mistakes in one checked file. Resolved rules are not applied. Each finding
 * names the rule, the symptom and the documented fix, in the finding's own message.
 */
export function knownMistakeFindings(
  family: string,
  document: { root: BlockNode },
  context: KnownMistakeContext = {},
  rules: readonly KnownMistakeRule[] = knownMistakeRules,
): KnownMistakeFinding[] {
  const findings: KnownMistakeFinding[] = [];
  for (const rule of activeKnownMistakes(undefined, rules)) {
    const detector = detectors[rule.id];
    const families = ruleFamilies[rule.id];
    if (detector === undefined || families === undefined) continue;
    if (families !== 'any' && !families.includes(family)) continue;
    for (const hit of detector(document, family, context))
      findings.push({
        code: `KNOWN_MISTAKE_${rule.id.toUpperCase()}`,
        command: hit.node.key.value,
        offset: hit.node.start,
        end: hit.node.end,
        message: `${hit.message ?? rule.title}. ${rule.symptom} Fix: ${rule.fix}`.slice(0, 500),
        rule,
      });
  }
  return findings;
}
