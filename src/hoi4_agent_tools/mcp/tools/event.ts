import { registerLegacyTaskTools } from '../server/legacy-task-tools.js';
import type { TaskToolDefinition } from '../server/task-tool-definition.js';
import type { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';

import { z } from 'zod/v4';
import {
  helperExpansionRequestSchema,
  helperExpansionSummarySchema,
} from '../../schemas/helper-expansion.js';
import {
  eventDirectionSchema,
  eventGraphReferenceSchema,
  eventImpactSubjectSchema,
  eventInspectModeSchema,
  eventProposedSourceSchema,
  eventRenderViewSchema,
  eventSelectorSchema,
  eventInspectRequestSchema,
  eventRenderRequestSchema,
  validateEventInspectToolRequest,
  eventStateSubjectSchema,
} from '../../schemas/event.js';
import { compactValidatedInputSchema } from '../server/context-schemas.js';
import { nonNegativeIntegerSchema, sha256Schema } from '../server/output-schemas.js';
import { strictOperationResultSchema } from '../server/result.js';

// The selector is published in full: it is the field agents most often get wrong. A plain
// string ("my_ns.12", "my_ns", "events/file.txt") is also accepted and normalized.
const nestedSelectorSchema = eventSelectorSchema;
const nestedEndpointSchema = compactValidatedInputSchema(
  eventSelectorSchema,
  'Same shape as selector, or a plain event ID string.',
);
const nestedStateSubjectSchema = compactValidatedInputSchema(
  eventStateSubjectSchema,
  'State kind and name.',
);
const nestedImpactSubjectSchema = compactValidatedInputSchema(
  eventImpactSubjectSchema,
  'Impact kind and name.',
);
const nestedGraphReferenceSchema = compactValidatedInputSchema(
  eventGraphReferenceSchema,
  'Cached revision or graph artifact URI.',
);
const nestedProposedSourceSchema = compactValidatedInputSchema(
  eventProposedSourceSchema,
  'In-memory source overlay; never written.',
);

const eventInspectInputSchema = z
  .object({
    ...eventInspectRequestSchema.shape,
    selector: nestedSelectorSchema.optional(),
    from: nestedEndpointSchema.optional(),
    to: nestedEndpointSchema.optional(),
    stateSubject: nestedStateSubjectSchema.optional(),
    impactSubject: nestedImpactSubjectSchema.optional(),
    helperExpansion: compactValidatedInputSchema(
      helperExpansionRequestSchema,
      'Bounded helper paths; opaque continuationUri resumes the same source and roots. See docs/events.md.',
    ).optional(),
    before: nestedGraphReferenceSchema.optional(),
    after: nestedGraphReferenceSchema.optional(),
    proposedSources: z.array(nestedProposedSourceSchema).min(1).max(64).optional(),
  })
  .strict()
  .superRefine(validateEventInspectToolRequest);

const eventRenderInputSchema = z
  .object({
    ...eventRenderRequestSchema.shape,
    selector: nestedSelectorSchema.optional(),
  })
  .strict();

const eventGraphCountsSchema = z
  .object({
    events: nonNegativeIntegerSchema,
    options: nonNegativeIntegerSchema,
    entries: nonNegativeIntegerSchema,
    helpers: nonNegativeIntegerSchema,
    unresolvedNodes: nonNegativeIntegerSchema,
    terminals: nonNegativeIntegerSchema,
    edges: nonNegativeIntegerSchema,
    derivedEdges: nonNegativeIntegerSchema,
    stateAccesses: nonNegativeIntegerSchema,
    issues: nonNegativeIntegerSchema,
    diagnostics: nonNegativeIntegerSchema,
    blockingDiagnostics: nonNegativeIntegerSchema,
    skippedSources: nonNegativeIntegerSchema,
    artifacts: nonNegativeIntegerSchema,
  })
  .strict();

const inspectBoundarySchema = z
  .object({
    direction: eventDirectionSchema,
    maxDepth: nonNegativeIntegerSchema,
    maxNodes: nonNegativeIntegerSchema,
    maxEdges: nonNegativeIntegerSchema,
    expandHelpers: z.boolean(),
    refresh: z.boolean(),
  })
  .strict();

const renderHashSchema = z
  .object({
    json: sha256Schema,
    svg: sha256Schema,
    png: sha256Schema,
    html: sha256Schema.optional(),
  })
  .strict();

const countMapSchema = z.record(z.string().max(256), nonNegativeIntegerSchema);
const inlineIdsSchema = z.array(z.string().max(256)).max(20);

/** Bounded inline answer of an inspection; see docs/events.md. */
const eventInspectSummarySchema = z
  .object({
    issues: nonNegativeIntegerSchema.optional(),
    byClassification: countMapSchema.optional(),
    byLayer: countMapSchema.optional(),
    topCodes: countMapSchema.optional(),
    findings: z
      .array(
        z
          .object({
            code: z.string().max(256),
            classification: z.enum([
              'confirmed_error',
              'probable_defect',
              'design_warning',
              'unresolved_analysis',
            ]),
            confidence: z.enum(['confirmed', 'high', 'medium', 'low', 'unresolved']),
            message: z.string().max(300),
            path: z.string().max(1024).optional(),
            line: nonNegativeIntegerSchema.optional(),
            subject: z.string().max(1024).optional(),
          })
          .strict(),
      )
      .max(10)
      .optional(),
    trace: z
      .object({
        nodes: nonNegativeIntegerSchema,
        edges: nonNegativeIntegerSchema,
        events: nonNegativeIntegerSchema,
        eventIds: inlineIdsSchema,
        entryPoints: inlineIdsSchema,
        helpers: inlineIdsSchema,
        boundaryNodes: nonNegativeIntegerSchema,
        truncated: z.boolean(),
      })
      .strict()
      .optional(),
    flow: z
      .object({
        subject: z.string().max(1024),
        producers: nonNegativeIntegerSchema,
        consumers: nonNegativeIntegerSchema,
        clears: nonNegativeIntegerSchema,
        links: nonNegativeIntegerSchema,
        unproducedReads: nonNegativeIntegerSchema,
        producedAt: z.array(z.string().max(1100)).max(8),
        readAt: z.array(z.string().max(1100)).max(8),
      })
      .strict()
      .optional(),
    entryPoints: nonNegativeIntegerSchema.optional(),
    entryKinds: countMapSchema.optional(),
    automaticEvents: nonNegativeIntegerSchema.optional(),
    callerlessTriggeredEvents: nonNegativeIntegerSchema.optional(),
    callerlessTriggeredByLayer: countMapSchema.optional(),
    callerlessTriggeredEventIds: inlineIdsSchema.optional(),
    cycles: nonNegativeIntegerSchema.optional(),
    found: z.boolean().optional(),
    steps: nonNegativeIntegerSchema.optional(),
    eventIds: inlineIdsSchema.optional(),
    failureReason: z.string().max(64).optional(),
    failureMessage: z.string().max(1024).optional(),
    unresolvedAssumptions: nonNegativeIntegerSchema.optional(),
    direct: nonNegativeIntegerSchema.optional(),
    upstream: nonNegativeIntegerSchema.optional(),
    downstream: nonNegativeIntegerSchema.optional(),
    stateAccesses: nonNegativeIntegerSchema.optional(),
    affectedRoots: nonNegativeIntegerSchema.optional(),
    affectedTerminals: nonNegativeIntegerSchema.optional(),
    wouldDisconnect: nonNegativeIntegerSchema.optional(),
    wouldDisconnectTerminals: nonNegativeIntegerSchema.optional(),
    unresolved: nonNegativeIntegerSchema.optional(),
    sampleDownstream: z.array(z.string().max(1024)).max(20).optional(),
  })
  .strict();

const eventInspectDataSchema = z
  .object({
    mode: eventInspectModeSchema,
    analysisMode: z.enum(['full', 'focused']),
    revision: sha256Schema,
    graphHash: sha256Schema,
    counts: eventGraphCountsSchema,
    helperExpansion: helperExpansionSummarySchema.optional(),
    summary: eventInspectSummarySchema.optional(),
    boundary: inspectBoundarySchema,
  })
  .strict();

const eventWindowDataSchema = z
  .object({
    view: z.literal('window'),
    eventId: z.string().max(256),
    eventType: z.enum([
      'country_event',
      'news_event',
      'state_event',
      'unit_leader_event',
      'operative_leader_event',
    ]),
    windowName: z.string().max(128),
    revision: sha256Schema,
    scenarioId: z.string().max(128),
    optionCount: nonNegativeIntegerSchema,
    picture: z.string().max(512).optional(),
    width: nonNegativeIntegerSchema.optional(),
    height: nonNegativeIntegerSchema.optional(),
    offlineRepresentation: z.literal(true),
    fidelityNote: z.string().max(2_000),
    approximations: z.array(z.string().max(1_000)).max(32),
    omittedGuiFindings: nonNegativeIntegerSchema,
    fidelityCounts: z.record(z.string().max(64), nonNegativeIntegerSchema),
  })
  .strict();

const eventWindowsDataSchema = z
  .object({
    view: z.literal('window'),
    revision: sha256Schema,
    selectedEvents: nonNegativeIntegerSchema,
    windows: z
      .array(
        z
          .object({
            eventId: z.string().max(256),
            eventType: z.string().max(64),
            windowName: z.string().max(128),
            artifact: z.string().max(512),
            width: nonNegativeIntegerSchema,
            height: nonNegativeIntegerSchema,
            findings: z.array(z.string().max(128)).max(32),
          })
          .strict(),
      )
      .max(30),
    skipped: z
      .array(z.object({ eventId: z.string().max(256), code: z.string().max(128) }).strict())
      .max(100),
    nextAfterEventId: z.string().max(256).optional(),
    offlineRepresentation: z.literal(true),
    fidelityNote: z.string().max(2_000),
  })
  .strict();

const eventRenderOutputSchema = strictOperationResultSchema(
  z.union([
    eventWindowDataSchema,
    eventWindowsDataSchema,
    z
      .object({
        view: eventRenderViewSchema.exclude(['window']),
        analysisMode: z.enum(['full', 'focused']),
        revision: sha256Schema,
        graphHash: sha256Schema,
        layoutHash: sha256Schema,
        hashes: renderHashSchema,
        counts: eventGraphCountsSchema.extend({
          selectedNodes: nonNegativeIntegerSchema,
          omittedNodes: nonNegativeIntegerSchema,
          branchRenders: nonNegativeIntegerSchema,
          omittedBranchRenders: nonNegativeIntegerSchema,
        }),
        boundary: z
          .object({
            direction: eventDirectionSchema,
            maxDepth: nonNegativeIntegerSchema,
            maxNodes: nonNegativeIntegerSchema,
            expandHelpers: z.boolean(),
            includeHtml: z.boolean(),
            refresh: z.boolean(),
          })
          .strict(),
      })
      .strict(),
  ]),
);

const eventCompareDataSchema = z
  .object({
    beforeRevision: sha256Schema,
    afterRevision: sha256Schema,
    beforeGraphHash: sha256Schema,
    afterGraphHash: sha256Schema,
    renderHashes: renderHashSchema.optional(),
    counts: z
      .object({
        changes: nonNegativeIntegerSchema,
        selectedChanges: nonNegativeIntegerSchema.optional(),
        omittedChanges: nonNegativeIntegerSchema.optional(),
        unattributedChanges: nonNegativeIntegerSchema.optional(),
        selectedBeforeNodes: nonNegativeIntegerSchema.optional(),
        selectedAfterNodes: nonNegativeIntegerSchema.optional(),
        addedNodes: nonNegativeIntegerSchema,
        removedNodes: nonNegativeIntegerSchema,
        changedNodes: nonNegativeIntegerSchema,
        addedEdges: nonNegativeIntegerSchema,
        removedEdges: nonNegativeIntegerSchema,
        changedEdges: nonNegativeIntegerSchema,
        addedStateAccesses: nonNegativeIntegerSchema,
        removedStateAccesses: nonNegativeIntegerSchema,
        changedStateAccesses: nonNegativeIntegerSchema,
        addedStateLinks: nonNegativeIntegerSchema,
        removedStateLinks: nonNegativeIntegerSchema,
        changedStateLinks: nonNegativeIntegerSchema,
        addedDiagnostics: nonNegativeIntegerSchema,
        resolvedDiagnostics: nonNegativeIntegerSchema,
        addedUnresolved: nonNegativeIntegerSchema,
        resolvedUnresolved: nonNegativeIntegerSchema,
        disconnectedRoots: nonNegativeIntegerSchema,
        disconnectedBranches: nonNegativeIntegerSchema,
        disconnectedTerminals: nonNegativeIntegerSchema,
        beforeSkippedSources: nonNegativeIntegerSchema,
        afterSkippedSources: nonNegativeIntegerSchema,
        artifacts: nonNegativeIntegerSchema,
      })
      .strict(),
    boundary: z
      .object({
        proposedSources: nonNegativeIntegerSchema,
        selector: eventSelectorSchema.optional(),
        maxChainNodes: nonNegativeIntegerSchema.optional(),
        selectionTruncated: z.boolean().optional(),
        render: z.boolean(),
        maxRenderNodes: nonNegativeIntegerSchema,
        refresh: z.boolean(),
      })
      .strict(),
  })
  .strict();

const eventInspectOutputSchema = strictOperationResultSchema(
  z.union([eventInspectDataSchema, eventCompareDataSchema]),
);

const readOnlyEventTool = {
  readOnlyHint: true,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: false,
} as const;

export const eventTaskTools = [
  {
    name: 'hoi4.event_inspect',
    title: 'Inspect event chains',
    description:
      'Follow event chains and explain their options, conditions, timing and state changes. Find broken calls, inspect affected events or compare revisions with mode compare. Example: {"mode":"trace","selector":"my_mod.1","direction":"downstream"}; a selector is an event ID, a namespace, my_mod.* or a file. Returns counts and the main findings inline; the full source-linked report is a resource.',
    inputSchema: eventInspectInputSchema,
    outputSchema: eventInspectOutputSchema,
    annotations: readOnlyEventTool,
  },
  {
    name: 'hoi4.event_render',
    title: 'Preview event chains',
    description:
      'Preview event routes, options, timing, state and scope as JSON, SVG and PNG. Example: {"view":"overview","selector":"my_mod"}. View window draws event popups: one event, or a file, namespace or manifest page by page. Windows also come back inline, up to 6 per call; images are linked artifacts. Calls that cannot be resolved statically stay explicit unresolved edges.',
    inputSchema: eventRenderInputSchema,
    outputSchema: eventRenderOutputSchema,
    annotations: readOnlyEventTool,
  },
] satisfies readonly TaskToolDefinition[];

export function registerEventTools(server: McpServer): void {
  registerLegacyTaskTools(server, eventTaskTools);
}
