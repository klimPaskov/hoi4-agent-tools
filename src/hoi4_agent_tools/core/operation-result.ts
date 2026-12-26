import { z } from 'zod/v4';
import { artifactPartialReadNotice } from './artifact-resource.js';
import { canonicalJson } from './canonical.js';
import type { Diagnostic } from './diagnostics.js';
import type { ServiceResult } from './result.js';
import { ServiceError, MAX_INLINE_ARTIFACT_LINKS } from './result.js';
export { MAX_INLINE_ARTIFACT_LINKS } from './result.js';
import { diagnosticSchema } from '../schemas/common.js';
import { artifactLinkSchema, validationSummarySchema } from '../schemas/transaction.js';

// Agents act on the mod's own files; a long inventory of scanned game files is linked evidence.
export const MAX_INLINE_FILES_SCANNED = 12;
/**
 * Resource links shown beside the summary. Every artifact stays in `structuredContent.artifacts`,
 * which clients show as well, so a long gallery is not listed twice; images and reports come first.
 */
export const MAX_CONTENT_RESOURCE_LINKS = 8;
const linkPriority = (mimeType: string): number =>
  mimeType === 'image/png'
    ? 0
    : mimeType === 'text/html'
      ? 2
      : mimeType === 'image/svg+xml'
        ? 3
        : 1;
export const MAX_INLINE_PROPOSED_FILES = 64;
export const MAX_INLINE_CHANGED_FILES = 64;
export const MAX_INLINE_DIAGNOSTICS = 20;
export const MAX_INLINE_BLOCKERS = 20;
export const MAX_INLINE_VALIDATION_CHECKS = 5;
// Leave headroom for the enclosing JSON-RPC response and transport metadata.
export const MAX_TOOL_RESULT_BYTES = 32_768;
const deferredFilesDiagnostic = Symbol('deferredFilesDiagnostic');

const operationResultBaseSchema = z
  .object({
    status: z.enum(['ok', 'blocked', 'error']),
    code: z.string().max(256),
    workspaceId: z.string().max(64),
    filesScanned: z.array(z.string().max(4096)).max(MAX_INLINE_FILES_SCANNED),
    proposedFiles: z.array(z.string().max(1024)).max(MAX_INLINE_PROPOSED_FILES),
    changedFiles: z.array(z.string().max(1024)).max(MAX_INLINE_CHANGED_FILES),
    diagnostics: z.array(diagnosticSchema).max(MAX_INLINE_DIAGNOSTICS),
    artifacts: z.array(artifactLinkSchema).max(MAX_INLINE_ARTIFACT_LINKS),
    validation: validationSummarySchema,
    blockers: z
      .array(
        z
          .object({
            code: z.string().max(256),
            message: z.string().max(4096),
            details: z.record(z.string().max(256), z.unknown()).optional(),
          })
          .strict(),
      )
      .max(MAX_INLINE_BLOCKERS),
  })
  .strict();

export const operationResultSchema = operationResultBaseSchema
  .extend({ data: z.record(z.string().max(256), z.unknown()) })
  .strict();

const emptyToolDataSchema = z.object({}).strict();
const compactPublicOperationResultSchema = z
  .object({
    status: z.enum(['ok', 'blocked', 'error']),
    code: z.string(),
    workspaceId: z.string(),
    filesScanned: z.array(z.unknown()).optional(),
    proposedFiles: z.array(z.unknown()).optional(),
    changedFiles: z.array(z.unknown()).optional(),
    diagnostics: z.array(z.unknown()).max(MAX_INLINE_DIAGNOSTICS).optional(),
    artifacts: z.array(z.unknown()).max(MAX_INLINE_ARTIFACT_LINKS).optional(),
    validation: z.unknown(),
    blockers: z.array(z.unknown()).optional(),
    data: z.object({}).catchall(z.unknown()),
  })
  .strict();

/**
 * Collections a compact tool result leaves out when they are empty. The reference tools answer
 * most often, so their answers do not repeat six empty lists; an absent list is empty.
 */
const OMITTED_WHEN_EMPTY = [
  'filesScanned',
  'proposedFiles',
  'changedFiles',
  'diagnostics',
  'artifacts',
  'blockers',
] as const;

/** The published envelope: the same fields, with empty collections and empty checks optional. */
const publicOperationResultBaseSchema = operationResultBaseSchema
  .partial({
    filesScanned: true,
    proposedFiles: true,
    changedFiles: true,
    diagnostics: true,
    artifacts: true,
    blockers: true,
  })
  .extend({ validation: validationSummarySchema.partial({ checks: true }) })
  .strict();

/** Drop the empty collections and empty validation checks from a structured result. */
export function withoutEmptyCollections(
  structured: Record<string, unknown>,
): Record<string, unknown> {
  const omitted = new Set<string>(OMITTED_WHEN_EMPTY);
  const result: Record<string, unknown> = Object.fromEntries(
    Object.entries(structured).filter(
      ([key, value]) => !(omitted.has(key) && Array.isArray(value) && value.length === 0),
    ),
  );
  const validation = result.validation;
  if (
    validation !== null &&
    typeof validation === 'object' &&
    'checks' in validation &&
    Array.isArray(validation.checks) &&
    validation.checks.length === 0
  ) {
    const { checks: _checks, ...rest } = validation as Record<string, unknown>;
    result.validation = rest;
  }
  return result;
}

/**
 * Advertise one compact operation envelope while retaining exact per-tool runtime validation.
 * The generic operation-result schema remains available for stored envelopes.
 */
export function strictOperationResultSchema(successDataSchema: z.ZodType) {
  const exactSchema = publicOperationResultBaseSchema
    .extend({ data: z.union([emptyToolDataSchema, successDataSchema]) })
    .strict();
  return compactPublicOperationResultSchema.superRefine((value, context) => {
    const parsed = exactSchema.safeParse(value);
    if (parsed.success) return;
    for (const issue of parsed.error.issues) {
      context.addIssue({ code: 'custom', path: issue.path, message: issue.message });
    }
  });
}

/**
 * Check a finished answer against its tool's exact schema before it is sent. An answer that still
 * has the published envelope is delivered even when a field of its data is unknown to that schema:
 * the work is done, and a rewrite has already changed files. The mismatch goes to the server log.
 */
export function checkFinishedAnswer(tool: string, schema: z.ZodType, structured: unknown): void {
  const exact = schema.safeParse(structured);
  if (exact.success) return;
  if (!compactPublicOperationResultSchema.safeParse(structured).success) throw exact.error;
  process.stderr.write(
    `${JSON.stringify({
      level: 'error',
      event: 'answer_schema_mismatch',
      tool,
      fields: exact.error.issues.slice(0, 8).map(({ path }) => path.join('.')),
    })}\n`,
  );
}

/** Keep source inventories compact; complete inventories belong in linked resources. */
export function setInlineFilesScanned(
  result: ServiceResult<unknown>,
  files: readonly string[],
): void {
  // Mod files first: they are the ones an agent can change.
  const ordered = [
    ...files.filter((file) => file.startsWith('mod:')),
    ...files.filter((file) => !file.startsWith('mod:')),
  ];
  result.filesScanned = ordered.slice(0, MAX_INLINE_FILES_SCANNED);
  if (files.length <= MAX_INLINE_FILES_SCANNED) return;
  const truncation: Diagnostic = {
    code: 'MCP_INLINE_FILES_TRUNCATED',
    severity: 'info',
    category: 'configuration',
    message: `Inline source inventory is limited to ${MAX_INLINE_FILES_SCANNED} paths; use the linked resource for the complete inventory`,
    details: {
      total: files.length,
      returned: MAX_INLINE_FILES_SCANNED,
    },
  };
  Object.defineProperty(result, deferredFilesDiagnostic, {
    value: truncation,
    enumerable: false,
    configurable: true,
  });
  result.diagnostics = [truncation, ...result.diagnostics].slice(0, MAX_INLINE_DIAGNOSTICS);
}

function preserveDeferredFilesDiagnostic(result: ServiceResult<unknown>): ServiceResult<unknown> {
  const deferred = (result as ServiceResult<unknown> & { [deferredFilesDiagnostic]?: Diagnostic })[
    deferredFilesDiagnostic
  ];
  if (deferred === undefined || result.diagnostics.some(({ code }) => code === deferred.code)) {
    return result;
  }
  return {
    ...result,
    diagnostics: [deferred, ...result.diagnostics].slice(0, MAX_INLINE_DIAGNOSTICS),
  };
}

/**
 * When a result is too large, keep the first few diagnostics with their code, message and
 * location only; the linked evidence holds the rest.
 */
function essentialDiagnostics(diagnostics: readonly Diagnostic[]): Diagnostic[] {
  const kept: Diagnostic[] = [];
  let bytes = 0;
  for (const diagnostic of diagnostics) {
    if (diagnostic.code === 'MCP_RESPONSE_TRUNCATED' || kept.length >= 5) continue;
    const essential: Diagnostic = {
      code: diagnostic.code.slice(0, 256),
      severity: diagnostic.severity,
      category: diagnostic.category,
      message: diagnostic.message.slice(0, 300),
      ...(diagnostic.location === undefined
        ? {}
        : {
            location: {
              ...diagnostic.location,
              path: diagnostic.location.path.slice(0, 512),
              ...(diagnostic.location.symbol === undefined
                ? {}
                : { symbol: diagnostic.location.symbol.slice(0, 128) }),
            },
          }),
    };
    bytes += Buffer.byteLength(JSON.stringify(essential), 'utf8');
    if (bytes > 6_000) break;
    kept.push(essential);
  }
  return kept;
}

/**
 * The first paths of a list that fit in `budget` bytes. A truncated reply keeps them, with the
 * total, so a write that changed files never reads as one that changed nothing.
 */
function leadingPaths(paths: readonly string[], budget: number): string[] {
  const kept: string[] = [];
  let bytes = 0;
  for (const path of paths) {
    bytes += Buffer.byteLength(JSON.stringify(path), 'utf8') + 1;
    if (bytes > budget) break;
    kept.push(path);
  }
  return kept;
}

/** How many files the reply named before any inline cap, so a cut reply still reports them. */
interface FileTotals {
  changedFiles: number;
  proposedFiles: number;
  filesScanned: number;
}

function boundedResult(
  result: ServiceResult<unknown>,
  actualBytes: number,
  totals: FileTotals,
): ServiceResult<unknown> {
  const changedFiles = leadingPaths(result.changedFiles, 4_096);
  const proposedFiles = leadingPaths(result.proposedFiles, 2_048);
  const fileCounts = {
    changedFilesTotal: totals.changedFiles,
    changedFilesShown: changedFiles.length,
    proposedFilesTotal: totals.proposedFiles,
    proposedFilesShown: proposedFiles.length,
    filesScannedTotal: totals.filesScanned,
  };
  const hasLinkedEvidence = result.artifacts.length > 0;
  const truncationDiagnostic: Diagnostic = {
    code: 'MCP_RESPONSE_TRUNCATED',
    severity: 'warning',
    category: 'configuration',
    message: hasLinkedEvidence
      ? 'Tool output exceeded the wire budget; inspect the linked evidence for complete details'
      : 'Tool output exceeded the wire budget; nonessential inline details were omitted',
    details: { actualBytes, maxBytes: MAX_TOOL_RESULT_BYTES, ...fileCounts },
  };
  const compactData =
    result.data !== null && typeof result.data === 'object' && !Array.isArray(result.data)
      ? (result.data as Record<string, unknown>)
      : {};
  return {
    status: result.status,
    code: result.code.slice(0, 256),
    workspaceId: result.workspaceId.slice(0, 64),
    filesScanned: [],
    proposedFiles,
    changedFiles,
    diagnostics: [truncationDiagnostic, ...essentialDiagnostics(result.diagnostics)],
    artifacts: result.artifacts
      .slice(0, 1)
      .map(({ description: _description, ...artifact }) => artifact),
    validation: { passed: result.validation.passed, checks: [] },
    blockers:
      result.status === 'ok'
        ? []
        : [
            {
              code: 'MCP_RESPONSE_TRUNCATED',
              message: hasLinkedEvidence
                ? 'Tool output exceeded the wire budget; inspect the linked evidence for complete details'
                : 'Tool output exceeded the wire budget; nonessential inline details were omitted',
              details: {
                actualBytes,
                maxBytes: MAX_TOOL_RESULT_BYTES,
                artifactLinksTotal: result.artifacts.length,
              },
            },
          ],
    data: jsonBytesWithin(compactData, 2_048) ? compactData : {},
  };
}

const inlineImages = new WeakMap<ServiceResult<unknown>, readonly ToolResultImage[]>();

/** Pictures `toolResult` sends with this result, so an agent sees them without a second call. */
export function setInlineImages(
  result: ServiceResult<unknown>,
  images: readonly ToolResultImage[],
): void {
  inlineImages.set(result, images);
}

/** An image carried in the response itself, for clients that cannot or should not fetch a link. */
export interface ToolResultImage {
  /** Base64 of the encoded image. */
  data: string;
  mimeType: string;
}

/**
 * Images are outside the 32 KiB structured-result budget; they have their own: a response never
 * carries more than this many base64 characters of images.
 */
export const MAX_TOOL_RESULT_IMAGE_CHARACTERS = 3_000_000;

interface ToolResultOutput {
  [key: string]: unknown;
  content: Array<
    | { type: 'text'; text: string }
    | { type: 'image'; data: string; mimeType: string }
    | {
        type: 'resource_link';
        uri: string;
        name: string;
        mimeType: string;
        description?: string;
        size?: number;
      }
  >;
  structuredContent: Record<string, unknown>;
  isError?: boolean;
}

function jsonStringBytes(value: string): number {
  let bytes = 2 + Buffer.byteLength(value, 'utf8');
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code === 0x22 || code === 0x5c) bytes += 1;
    else if (code <= 0x1f) bytes += [0x08, 0x09, 0x0a, 0x0c, 0x0d].includes(code) ? 1 : 5;
    else if (code >= 0xd800 && code <= 0xdbff) {
      const next = value.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) index += 1;
      else bytes += 3;
    } else if (code >= 0xdc00 && code <= 0xdfff) bytes += 3;
  }
  return bytes;
}

function jsonBytesWithin(value: unknown, budget: number): boolean {
  let bytes = 0;
  const seen = new WeakSet<object>();
  const maximumDepth = 128;
  const add = (count: number): boolean => {
    bytes += count;
    return bytes <= budget;
  };
  const visit = (candidate: unknown, depth = 0): boolean => {
    if (depth > maximumDepth) return false;
    if (candidate === null) return add(4);
    if (typeof candidate === 'string') return add(jsonStringBytes(candidate));
    if (typeof candidate === 'number') {
      if (!Number.isFinite(candidate)) return false;
      return add(String(Object.is(candidate, -0) ? 0 : candidate).length);
    }
    if (typeof candidate === 'boolean') return add(candidate ? 4 : 5);
    if (Array.isArray(candidate)) {
      if (seen.has(candidate)) return false;
      seen.add(candidate);
      try {
        if (!add(2 + Math.max(0, candidate.length - 1))) return false;
        return candidate.every((entry) => visit(entry, depth + 1));
      } finally {
        seen.delete(candidate);
      }
    }
    if (typeof candidate === 'object') {
      const object = candidate as Record<string, unknown>;
      if (seen.has(object)) return false;
      seen.add(object);
      try {
        const entries = Object.entries(object).filter(([, entry]) => entry !== undefined);
        if (!add(2 + Math.max(0, entries.length - 1))) return false;
        for (const [key, entry] of entries) {
          if (!add(jsonStringBytes(key) + 1) || !visit(entry, depth + 1)) return false;
        }
        return true;
      } finally {
        seen.delete(object);
      }
    }
    return false;
  };
  return visit(value);
}

/** The most frequent diagnostic codes, so an omitted flood is still visible by kind. */
function diagnosticCodeCounts(diagnostics: readonly Diagnostic[]): Record<string, number> {
  const counts = new Map<string, number>();
  for (const { code } of diagnostics) counts.set(code, (counts.get(code) ?? 0) + 1);
  return Object.fromEntries(
    [...counts]
      .sort(
        ([leftCode, left], [rightCode, right]) =>
          right - left || (leftCode < rightCode ? -1 : leftCode > rightCode ? 1 : 0),
      )
      .slice(0, 12)
      .map(([code, count]) => [code.slice(0, 256), count]),
  );
}

function compactDetails(details: Record<string, unknown>): Record<string, unknown> {
  return jsonBytesWithin(details, 2_048) ? details : { truncated: true };
}

/** A passed check that only says its problem was not found carries nothing to act on. */
function withoutCleanChecks(result: ServiceResult<unknown>): ServiceResult<unknown> {
  const checks = result.validation.checks.filter(
    (check) => !(check.passed && check.message.endsWith('not detected.')),
  );
  return checks.length === result.validation.checks.length
    ? result
    : { ...result, validation: { ...result.validation, checks } };
}

function compactDescriptions(unfiltered: ServiceResult<unknown>): ServiceResult<unknown> {
  const result = withoutCleanChecks(unfiltered);
  const compactLocation = (location: Diagnostic['location']) =>
    location === undefined
      ? undefined
      : {
          ...location,
          path: location.path.slice(0, 1_024),
          ...(location.symbol === undefined ? {} : { symbol: location.symbol.slice(0, 256) }),
        };
  const collectionTotals = {
    filesScanned: result.filesScanned.length,
    proposedFiles: result.proposedFiles.length,
    changedFiles: result.changedFiles.length,
    diagnostics: result.diagnostics.length,
    artifacts: result.artifacts.length,
    validationChecks: result.validation.checks.length,
    blockers: result.blockers.length,
  };
  const collectionLimits = {
    filesScanned: MAX_INLINE_FILES_SCANNED,
    proposedFiles: MAX_INLINE_PROPOSED_FILES,
    changedFiles: MAX_INLINE_CHANGED_FILES,
    diagnostics: MAX_INLINE_DIAGNOSTICS,
    artifacts: MAX_INLINE_ARTIFACT_LINKS,
    validationChecks: MAX_INLINE_VALIDATION_CHECKS,
    blockers: MAX_INLINE_BLOCKERS,
  };
  const truncatedCollections: Record<string, { total: number; limit: number }> = Object.fromEntries(
    Object.entries(collectionTotals).flatMap(([name, total]) => {
      const limit = collectionLimits[name as keyof typeof collectionLimits];
      return total > limit ? [[name, { total, limit }]] : [];
    }),
  );
  if (
    Object.keys(truncatedCollections).length > 0 &&
    result.diagnostics.length > MAX_INLINE_DIAGNOSTICS - 1
  ) {
    truncatedCollections.diagnostics = {
      total: result.diagnostics.length,
      limit: MAX_INLINE_DIAGNOSTICS - 1,
    };
  }
  const needsTruncationDiagnostic = Object.keys(truncatedCollections).length > 0;
  const diagnosticSlots = Math.max(0, MAX_INLINE_DIAGNOSTICS - (needsTruncationDiagnostic ? 1 : 0));
  const hardDiagnostics = result.diagnostics.filter(
    ({ severity }) => severity === 'error' || severity === 'blocker',
  );
  // Within each class, diagnostics in the mod's own files come before game or dependency ones.
  const modFirst = (diagnostics: Diagnostic[]): Diagnostic[] => [
    ...diagnostics.filter(({ location }) => location?.path.startsWith('mod:') === true),
    ...diagnostics.filter(({ location }) => location?.path.startsWith('mod:') !== true),
  ];
  const priorityDiagnostics = modFirst(
    result.diagnostics.filter(
      ({ code, severity }) =>
        severity === 'error' || severity === 'blocker' || code === 'MCP_INLINE_FILES_TRUNCATED',
    ),
  );
  const otherDiagnostics = modFirst(
    result.diagnostics.filter((diagnostic) => !priorityDiagnostics.includes(diagnostic)),
  );
  const retainedPriorityDiagnostics = priorityDiagnostics.slice(0, diagnosticSlots);
  const retainedDiagnostics = [
    ...retainedPriorityDiagnostics,
    ...otherDiagnostics.slice(0, diagnosticSlots - retainedPriorityDiagnostics.length),
  ];
  const omittedHardDiagnostics = hardDiagnostics.filter(
    (diagnostic) => !retainedDiagnostics.includes(diagnostic),
  ).length;
  const compactDiagnostics = retainedDiagnostics.map((diagnostic) => ({
    ...diagnostic,
    code: diagnostic.code.slice(0, 256),
    message: diagnostic.message.slice(0, 1_024),
    ...(diagnostic.operationId === undefined
      ? {}
      : { operationId: diagnostic.operationId.slice(0, 256) }),
    ...(diagnostic.location === undefined
      ? {}
      : { location: compactLocation(diagnostic.location)! }),
    ...(diagnostic.related === undefined
      ? {}
      : {
          related: diagnostic.related.slice(0, 3).map((location) => compactLocation(location)!),
        }),
    ...(diagnostic.details === undefined ? {} : { details: compactDetails(diagnostic.details) }),
  }));
  const truncationDiagnostic: Diagnostic | undefined = needsTruncationDiagnostic
    ? {
        code: 'MCP_INLINE_COLLECTIONS_TRUNCATED',
        severity: omittedHardDiagnostics > 0 ? 'blocker' : 'info',
        category: 'configuration',
        message:
          result.artifacts.length > 0
            ? 'Large collections were bounded inline; linked resources retain bulk evidence'
            : 'Large collections were bounded inline',
        details: {
          collections: truncatedCollections,
          diagnosticsReturned: retainedDiagnostics.length,
          omittedHardDiagnostics,
          ...(result.diagnostics.length > retainedDiagnostics.length
            ? { codeCounts: diagnosticCodeCounts(result.diagnostics) }
            : {}),
        },
      }
    : undefined;
  return {
    ...result,
    filesScanned: result.filesScanned.slice(0, MAX_INLINE_FILES_SCANNED),
    proposedFiles: result.proposedFiles.slice(0, MAX_INLINE_PROPOSED_FILES),
    changedFiles: result.changedFiles.slice(0, MAX_INLINE_CHANGED_FILES),
    diagnostics:
      truncationDiagnostic === undefined
        ? compactDiagnostics
        : [truncationDiagnostic, ...compactDiagnostics],
    artifacts: result.artifacts.slice(0, MAX_INLINE_ARTIFACT_LINKS).map((artifact) => ({
      ...artifact,
      ...(artifact.description === undefined
        ? {}
        : { description: artifact.description.slice(0, 256) }),
    })),
    validation: {
      ...result.validation,
      checks: result.validation.checks.slice(0, MAX_INLINE_VALIDATION_CHECKS).map((check) => ({
        ...check,
        id: check.id.slice(0, 256),
        message: check.message.slice(0, 1_024),
      })),
    },
    blockers: result.blockers.slice(0, MAX_INLINE_BLOCKERS).map((blocker) => ({
      ...blocker,
      code: blocker.code.slice(0, 256),
      message: blocker.message.slice(0, 1_024),
      ...(blocker.details === undefined ? {} : { details: compactDetails(blocker.details) }),
    })),
  };
}

function buildToolResult(
  selected: ServiceResult<unknown>,
  imageCount = 0,
  compact = false,
): ToolResultOutput {
  const parsed = operationResultSchema.parse(selected);
  const structuredContent = compact ? withoutEmptyCollections(parsed) : parsed;
  const shown = selected.artifacts
    .map((artifact, order) => ({ artifact, order }))
    .sort(
      (left, right) =>
        linkPriority(left.artifact.mimeType) - linkPriority(right.artifact.mimeType) ||
        left.order - right.order,
    )
    .slice(0, MAX_CONTENT_RESOURCE_LINKS)
    .map(({ artifact }) => artifact);
  const links = shown.map((artifact) => {
    const partialNotice = artifactPartialReadNotice(artifact);
    const description =
      partialNotice === undefined
        ? artifact.description
        : `${artifact.description === undefined ? '' : `${artifact.description} `}${partialNotice}`;
    return {
      type: 'resource_link' as const,
      uri: artifact.uri,
      name: artifact.name,
      mimeType: artifact.mimeType,
      ...(description === undefined ? {} : { description }),
      ...(artifact.size === undefined ? {} : { size: artifact.size }),
    };
  });
  // Clients show an error's text, not its structured content, so an error or a blocked
  // result carries what went wrong and how to proceed in the text as well.
  const summary = canonicalJson({
    status: selected.status,
    code: selected.code,
    workspaceId: selected.workspaceId,
    artifactCount: selected.artifacts.length,
    ...(imageCount > 0 ? { inlineImages: imageCount } : {}),
    ...(selected.artifacts.length > shown.length
      ? { artifactsListedInStructuredContent: selected.artifacts.length }
      : {}),
    // Clients that show only the text still see why a check failed.
    ...(selected.validation.checks.some(({ passed }) => !passed)
      ? {
          failedChecks: selected.validation.checks
            .filter(({ passed }) => !passed)
            .slice(0, 3)
            .map(({ message }) => message.slice(0, 300)),
        }
      : {}),
    ...(selected.status === 'ok' || selected.blockers.length === 0
      ? {}
      : {
          blockers: selected.blockers.slice(0, 3).map(({ code, message, details }) => ({
            code,
            message,
            ...(details === undefined || Object.keys(details).length === 0
              ? {}
              : { details: compactDetails(details) }),
          })),
        }),
  });
  return {
    content: [{ type: 'text', text: summary }, ...links],
    structuredContent,
    ...(selected.status === 'error' ? { isError: true } : {}),
  };
}

export function toolResult(
  result: ServiceResult<unknown>,
  options: {
    images?: readonly ToolResultImage[];
    /** Leave out empty collections; the reference tools answer this way (maintainer decision R-4). */
    compact?: boolean;
  } = {},
): ToolResultOutput {
  let imageCharacters = 0;
  const images = (options.images ?? inlineImages.get(result) ?? []).filter((image) => {
    imageCharacters += image.data.length;
    return imageCharacters <= MAX_TOOL_RESULT_IMAGE_CHARACTERS;
  });
  const completeResult = preserveDeferredFilesDiagnostic(result);
  const compact = compactDescriptions(completeResult);
  const totals: FileTotals = {
    changedFiles: completeResult.changedFiles.length,
    proposedFiles: completeResult.proposedFiles.length,
    filesScanned: completeResult.filesScanned.length,
  };
  const estimatedBytes = jsonBytesWithin(compact, MAX_TOOL_RESULT_BYTES)
    ? Buffer.byteLength(canonicalJson(compact), 'utf8')
    : MAX_TOOL_RESULT_BYTES + 1;
  const selected =
    estimatedBytes > MAX_TOOL_RESULT_BYTES
      ? boundedResult(compact, estimatedBytes, totals)
      : compact;
  let output = buildToolResult(selected, images.length, options.compact);
  const wireBytes = Buffer.byteLength(canonicalJson(output), 'utf8');
  if (wireBytes > MAX_TOOL_RESULT_BYTES) {
    output = buildToolResult(
      boundedResult(compact, wireBytes, totals),
      images.length,
      options.compact,
    );
  }
  const finalBytes = Buffer.byteLength(canonicalJson(output), 'utf8');
  if (finalBytes > MAX_TOOL_RESULT_BYTES) {
    throw new Error('Constant MCP response-limit result exceeded its wire budget');
  }
  if (images.length === 0) return output;
  return {
    ...output,
    content: [
      ...output.content,
      ...images.map(({ data, mimeType }) => ({ type: 'image' as const, data, mimeType })),
    ],
  };
}

/** Paths in a message can name private folders; the file name is enough to act on. */
function withoutDirectories(message: string): string {
  return message
    .replace(/(?:[A-Za-z]:)?[\\/](?:[^\s'"`:\\/]+[\\/])+([^\s'"`:\\/]+)/gu, '$1')
    .slice(0, 300);
}

/**
 * An unexpected failure is a server defect. Name the error kind and its path-free message so
 * the caller can tell a malformed source from a bug, and say what to do next.
 */
export function internalServiceError(error: unknown): ServiceError {
  const kind = error instanceof Error ? error.name : typeof error;
  const message = error instanceof Error ? withoutDirectories(error.message) : '';
  return new ServiceError(
    'INTERNAL_ERROR',
    `Unexpected ${kind}${message.length > 0 ? `: ${message}` : ''}. Retry once with a narrower selector; if it repeats, report this message with the tool name and arguments.`,
  );
}

/** Name each exceeded review limit with its count, from the public numbers only. */
function exceededLimits(details: Record<string, unknown>): string {
  const exceeded = Object.entries(details).flatMap(([key, value]) => {
    const limit = details[`${key}Limit`];
    return typeof value === 'number' && typeof limit === 'number' && value > limit
      ? [`${key} ${value} of at most ${limit}`]
      : [];
  });
  return exceeded.length === 0 ? '' : `: ${exceeded.join(', ')}`;
}

/**
 * The refusal details a tool result may carry for this error: internal write details are reduced
 * to their public limits and path, stack and transaction fields are dropped. Applying it twice
 * gives the same details, so a job can store them and rebuild the same error envelope.
 */
export function publicServiceErrorDetails(serviceError: ServiceError): Record<string, unknown> {
  return serviceError.code.startsWith('TRANSACTION_')
    ? ['TRANSACTION_STRUCTURE_LIMIT', 'TRANSACTION_JOURNAL_LIMIT'].includes(serviceError.code)
      ? Object.fromEntries(
          Object.entries(serviceError.details).filter(
            ([key, value]) =>
              (key === 'remedy' && typeof value === 'string' && value.length <= 400) ||
              (key === 'blockingCodes' && typeof value === 'string' && value.length <= 400) ||
              ((key === 'baselineStated' || key === 'baselineMatched') &&
                typeof value === 'boolean') ||
              ([
                'files',
                'filesLimit',
                'operations',
                'operationsLimit',
                'readDependencies',
                'readDependenciesLimit',
                'artifacts',
                'artifactsLimit',
                'diagnostics',
                'diagnosticsLimit',
                'checks',
                'checksLimit',
                'preExistingDiagnostics',
                'newDiagnostics',
                'requestedWorkBytes',
                'plannedJournalBytes',
                'retainedBytes',
                'maximumBytes',
              ].includes(key) &&
                typeof value === 'number' &&
                Number.isSafeInteger(value) &&
                value >= 0),
          ),
        )
      : {}
    : (publicDetailValue(serviceError.details, 0, new WeakSet()) as Record<string, unknown>);
}

/** Key names compare lower-case without `_` or `-`, so `Absolute_Path` and `plan-hash` match. */
const DENIED_DETAIL_KEYS = new Set([
  'cause',
  'stack',
  'stacktrace',
  'absolutepath',
  'transactionid',
  'planhash',
  'rollbackstatus',
  'snippet',
  'sourcetext',
]);
const DETAIL_MAX_DEPTH = 8;
const DETAIL_CYCLE_MARKER = '[details omitted: cyclic]';
const DETAIL_DEEP_MARKER = '[details omitted: nested too deeply]';
/**
 * An absolute host path inside text: a drive path, a UNC (`\\server\share`) or `\\?\` path, a
 * `file://` URL, a `~/` path or a rooted path. A folder name may hold one space ("John Smith"); a path ends at `,` `;` `(` `)`, at a space followed by a word without a slash, and its last name ends at
 * whitespace. A relative path with a slash in it never matches, because the match must start at a
 * boundary.
 */
const ABSOLUTE_PATH_IN_TEXT =
  /(?<![A-Za-z0-9_.\-/\\~:])(?:file:\/\/\/?|\\\\\?\\|\\\\|~[\\/]|[A-Za-z]:[\\/]|[\\/])(?=\S)(?:[A-Za-z]:[\\/])?(?:[^\s\\/'"`<>|*?:,;()]+(?: [^\s\\/'"`<>|*?:,;()]+)?[\\/])*[^\s\\/'"`<>|*?:,;()]*/gu;

/** Text with every absolute host path reduced to its last name (or a marker when it has none). */
export function publicDetailText(value: string): string {
  return value.replace(ABSOLUTE_PATH_IN_TEXT, (match) => {
    const name = /[^\\/]+$/u.exec(match)?.[0] ?? '';
    return name.length === 0 || name.endsWith(':') ? '[host path]' : name;
  });
}

function denied(key: string): boolean {
  return DENIED_DETAIL_KEYS.has(key.toLowerCase().replace(/[_-]/gu, ''));
}

/**
 * The public form of one refusal detail value at any depth: denied keys (in any case or
 * spelling) are removed from every nested object, key names and text lose absolute host paths,
 * and a cyclic or too deep value becomes a marker, so nothing is dropped without a trace. A
 * `Date` becomes its ISO text, a `Map` an object, a `Set` an array and an `Error` its name and
 * path-free message. A cut at the depth limit keeps only the marker, not the data below it.
 */
function publicDetailValue(value: unknown, depth: number, seen: WeakSet<object>): unknown {
  if (typeof value === 'string') return publicDetailText(value);
  if (value === null || typeof value !== 'object') return value;
  if (value instanceof Date) return Number.isNaN(value.getTime()) ? null : value.toISOString();
  if (value instanceof Error)
    return `${value.name}: ${publicDetailText(value.message)}`.slice(0, 300);
  if (seen.has(value)) return DETAIL_CYCLE_MARKER;
  if (depth >= DETAIL_MAX_DEPTH) return DETAIL_DEEP_MARKER;
  seen.add(value);
  try {
    if (Array.isArray(value) || value instanceof Set)
      return [...value].map((member: unknown) => publicDetailValue(member, depth + 1, seen));
    const entries: [string, unknown][] =
      value instanceof Map
        ? [...value.entries()].map(([key, member]) => [String(key), member])
        : Object.entries(value);
    const result: Record<string, unknown> = {};
    for (const [key, member] of entries) {
      if (denied(key)) continue;
      // Two keys can collapse to the same text once their paths are reduced.
      const base = publicDetailText(key);
      let name = base;
      for (let suffix = 2; Object.hasOwn(result, name); suffix += 1) name = `${base}_${suffix}`;
      // defineProperty, so a `__proto__` key stays data instead of changing the prototype.
      Object.defineProperty(result, name, {
        value: publicDetailValue(member, depth + 1, seen),
        enumerable: true,
        writable: true,
        configurable: true,
      });
    }
    return result;
  } finally {
    // A shared (not cyclic) object may appear twice, so only the current path counts.
    seen.delete(value);
  }
}

export function errorResult(
  error: unknown,
  workspaceId = '',
  context: {
    proposedFiles?: string[];
    changedFiles?: string[];
    artifacts?: ServiceResult['artifacts'];
    validation?: ServiceResult['validation'];
    data?: unknown;
  } = {},
): ReturnType<typeof toolResult> {
  const serviceError = error instanceof ServiceError ? error : internalServiceError(error);
  const internalWriteError = serviceError.code.startsWith('TRANSACTION_');
  const publicCode = internalWriteError
    ? `REWRITE_${serviceError.code.slice('TRANSACTION_'.length)}`
    : serviceError.code;
  const publicDetails = publicServiceErrorDetails(serviceError);
  const publicMessage = internalWriteError
    ? serviceError.code === 'TRANSACTION_STRUCTURE_LIMIT'
      ? `Rewrite exceeds the supported file, operation, validation, or evidence limits${exceededLimits(publicDetails)}`
      : serviceError.code === 'TRANSACTION_JOURNAL_LIMIT'
        ? 'The requested rewrite exceeds the bounded rollback storage allowance'
        : 'Rewrite could not be completed'
    : publicDetailText(serviceError.message);
  return toolResult({
    status: publicCode.includes('BLOCKED') ? 'blocked' : 'error',
    code: publicCode,
    workspaceId,
    filesScanned: [],
    proposedFiles: context.proposedFiles ?? [],
    changedFiles: context.changedFiles ?? [],
    diagnostics: [],
    artifacts: context.artifacts ?? [],
    validation: context.validation ?? { passed: false, checks: [] },
    blockers: [{ code: publicCode, message: publicMessage, details: publicDetails }],
    data: context.data ?? {},
  });
}
