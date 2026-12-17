import path from 'node:path';
import type { Diagnostic } from '../core/diagnostics.js';
import type { CoreEngine, ScanSnapshot } from '../core/engine.js';
import { emptyServiceResult, ServiceError, type ServiceResult } from '../core/result.js';
import type { ScannedFile } from '../core/scanner.js';
import {
  autonomousResultArtifacts,
  type TransactionExecutionResult,
} from '../core/transaction-execution.js';
import type { TransactionManifest } from '../core/transactions.js';
import {
  oobWriteDataSchema,
  type OobWriteData,
  type OobWriteRequest,
} from '../schemas/oob-write.js';
import {
  activeFiles,
  buildFacts,
  countryOobStems,
  normalized,
  OOB_SCAN_PATTERNS,
} from './facts.js';
import { planOobWrite, planWireOob, type OobWirePlan, type OobWritePlan } from './write-plan.js';

export interface OobWriteOperationContext {
  workspaceId: string;
  principal?: string;
  signal?: AbortSignal;
  progress?(completed: number, total: number, message: string): Promise<void>;
}

const DIFF_BUDGET_BYTES = 8_000;
const WIRE_DIFF_BUDGET_BYTES = 3_000;
const MAX_INLINE_PATHS = 8;
const MAX_INLINE_ARTIFACTS = 2;

function fail(code: string, message: string, details?: Record<string, unknown>): never {
  throw new ServiceError(code, message, details);
}

function isModFile(file: ScannedFile): boolean {
  return file.rootKind === 'mod' && file.shadowedBy === undefined;
}

/** The mod's own `history/units` files, the ones this tool may write. */
function modUnitFiles(snapshot: ScanSnapshot): ScannedFile[] {
  return snapshot.files.filter(
    (file) =>
      isModFile(file) && /^history\/units\/[^/]+\.txt$/u.test(normalized(file.relativePath)),
  );
}

/** The file the operation writes: an existing mod file, or the path of one createFile makes. */
type OobTarget = { file: ScannedFile } | { newPath: string };

function newOobFilePath(file: string): string {
  const relative = file.replaceAll('\\', '/').replace(/^\.\//u, '');
  if (
    !/^history\/units\/[^/\\:*?"<>|]+\.txt$/iu.test(relative) ||
    /\p{Cc}/u.test(relative) ||
    relative.includes('..')
  )
    fail(
      'OOB_WRITE_FILE_INVALID',
      `${file} is not a .txt file directly under history/units, so a new oob file cannot go there`,
      { file },
    );
  return relative;
}

function countryHistory(snapshot: ScanSnapshot, tag: string): ScannedFile | undefined {
  const prefix = `history/countries/${tag.toLowerCase()} - `;
  return activeFiles(
    snapshot,
    (relative) => relative.startsWith(prefix) && /^history\/countries\/[^/]+\.txt$/u.test(relative),
  )[0];
}

function countryFiles(snapshot: ScanSnapshot, history: ScannedFile): ScannedFile[] {
  const stems = new Set(countryOobStems(history).map((stem) => stem.toLowerCase()));
  return activeFiles(snapshot, (relative) => {
    const match = /^history\/units\/([^/]+)\.txt$/u.exec(relative);
    return match?.[1] !== undefined && stems.has(match[1]);
  });
}

function target(
  snapshot: ScanSnapshot,
  input: OobWriteRequest,
  ownFiles: readonly ScannedFile[],
): OobTarget {
  const files = modUnitFiles(snapshot);
  if (input.file !== undefined) {
    const named = files.find(
      ({ relativePath }) => normalized(relativePath) === normalized(input.file!),
    );
    if (named !== undefined) {
      if (input.operation === 'add' && input.createFile === true)
        fail('OOB_WRITE_FILE_EXISTS', `${named.relativePath} already exists; drop createFile`, {
          file: named.relativePath,
        });
      return { file: named };
    }
    if (input.operation !== 'add' || input.createFile !== true)
      fail(
        'OOB_WRITE_FILE_NOT_FOUND',
        `${input.file} is not a history/units file of the mod${input.operation === 'add' ? '; pass createFile: true to create it' : ''}`,
        { file: input.file, files: files.map(({ relativePath }) => relativePath).slice(0, 20) },
      );
    return { newPath: newOobFilePath(input.file) };
  }
  const ownMod = ownFiles.filter(isModFile);
  const candidates = ownMod.length > 0 ? ownMod : files;
  if (candidates.length === 1) return { file: candidates[0]! };
  fail(
    'OOB_WRITE_FILE_REQUIRED',
    candidates.length === 0
      ? 'The mod has no history/units file; name a new one with file and createFile: true'
      : `${candidates.length} history/units files of the mod could hold the block; name one with file`,
    { files: candidates.map(({ relativePath }) => relativePath).slice(0, 20) },
  );
}

export interface OobWriteComputed {
  plan: OobWritePlan;
  /** The file the write changes; absent when the call creates the file. */
  file: ScannedFile | undefined;
  wire: OobWirePlan | undefined;
  history: ScannedFile | undefined;
  data: OobWriteData;
  diagnostics: Diagnostic[];
}

function cut(diff: string, budget: number): string {
  return diff.length > budget ? `${diff.slice(0, budget)}\n` : diff;
}

export async function computeOobWrite(
  engine: CoreEngine,
  input: OobWriteRequest,
  context: OobWriteOperationContext,
  applied: boolean,
): Promise<OobWriteComputed> {
  if (input.wireOob === true && (input.operation !== 'add' || input.country === undefined))
    fail(
      'OOB_WRITE_INPUT_INVALID',
      input.country === undefined
        ? 'wireOob needs the country tag whose history gets the oob line'
        : 'wireOob goes with add only',
    );
  const snapshot = await engine.scan(
    context.workspaceId,
    { patterns: OOB_SCAN_PATTERNS },
    context.principal,
    context.signal,
  );
  let history: ScannedFile | undefined;
  let own: ScannedFile[] = [];
  if (input.country !== undefined) {
    history = countryHistory(snapshot, input.country);
    if (history === undefined)
      fail(
        'OOB_WRITE_COUNTRY_UNKNOWN',
        `No history/countries file of ${input.country} is defined, so its oob files and its oob line are not known`,
        { country: input.country },
      );
    own = countryFiles(snapshot, history);
  }
  const resolved = target(snapshot, input, own);
  const file = 'file' in resolved ? resolved.file : undefined;
  const targetPath = 'file' in resolved ? resolved.file.relativePath : resolved.newPath;
  const facts = buildFacts({ snapshot, input, path: targetPath, countryFiles: own });
  const planInput = {
    operation: input.operation,
    kind: input.kind,
    ...(input.target === undefined ? {} : { target: input.target }),
    ...(input.select === undefined ? {} : { select: input.select }),
    ...(input.template === undefined ? {} : { template: input.template }),
    ...(input.division === undefined ? {} : { division: input.division }),
    ...(input.fleet === undefined ? {} : { fleet: input.fleet }),
    ...(input.airWings === undefined ? {} : { airWings: input.airWings }),
  };
  const plan = await planOobWrite(targetPath, planInput, facts, file?.bytes);
  let wire: OobWirePlan | undefined;
  if (input.wireOob === true && history !== undefined) {
    if (!isModFile(history))
      fail(
        'OOB_WRITE_COUNTRY_NOT_IN_MOD',
        `${history.relativePath} belongs to the game, not the mod; override it in the mod first, then wire the oob line`,
        { path: history.relativePath },
      );
    wire = await planWireOob(
      history.relativePath,
      path.posix.basename(targetPath, path.posix.extname(targetPath)),
      history.bytes,
    );
  }
  const diagnostics: Diagnostic[] = plan.warnings.map(({ code, message }) => ({
    code,
    severity: 'warning',
    category: 'reference',
    message,
  }));
  const data = oobWriteDataSchema.parse({
    operation: plan.operation,
    kind: plan.kind,
    id: plan.id,
    path: plan.path,
    applied,
    diff: cut(plan.diff, DIFF_BUDGET_BYTES),
    diffTruncated: plan.diff.length > DIFF_BUDGET_BYTES,
    untouchedDefinitions: plan.untouchedDefinitions,
    template: plan.template,
    wired:
      wire === undefined
        ? null
        : {
            path: wire.path,
            previousOob: wire.previousOob,
            diff: cut(wire.diff, WIRE_DIFF_BUDGET_BYTES),
          },
    warnings: plan.warnings,
  });
  return { plan, file, wire, history, data, diagnostics };
}

export type OobWriteOutcome = 'preview' | 'applied' | 'unchanged' | 'blocked';

function resultFor(
  workspaceId: string,
  data: OobWriteData,
  outcome: OobWriteOutcome,
): ServiceResult<OobWriteData> {
  const result = emptyServiceResult(workspaceId, data);
  result.code =
    outcome === 'preview'
      ? 'OOB_WRITE_PREVIEW'
      : outcome === 'applied'
        ? 'OOB_WRITE_APPLIED'
        : outcome === 'unchanged'
          ? 'OOB_WRITE_UNCHANGED'
          : 'OOB_WRITE_BLOCKED';
  result.status = outcome === 'blocked' ? 'blocked' : 'ok';
  result.proposedFiles = [data.path, ...(data.wired === null ? [] : [data.wired.path])].slice(
    0,
    MAX_INLINE_PATHS,
  );
  return result;
}

function unchanged(computed: OobWriteComputed): boolean {
  const { plan, file, wire } = computed;
  return file !== undefined && plan.bytes.equals(file.bytes) && !wire?.changed;
}

/** `apply: false`: the diff of the files the call would change, and nothing written. */
export async function previewOobWrite(
  engine: CoreEngine,
  input: OobWriteRequest,
  context: OobWriteOperationContext,
): Promise<ServiceResult<OobWriteData>> {
  await context.progress?.(0, 2, "Reading the mod's orders of battle");
  const computed = await computeOobWrite(engine, input, context, false);
  const result = resultFor(
    context.workspaceId,
    computed.data,
    unchanged(computed) ? 'unchanged' : 'preview',
  );
  result.diagnostics = computed.diagnostics;
  await context.progress?.(2, 2, 'Order of battle preview ready');
  return result;
}

export interface OobWriteRecipe {
  data: OobWriteData;
  diagnostics: Diagnostic[];
}

/** `apply: true`: the same plan, as one validated transaction for atomic replacement. */
export async function prepareOobWrite(
  engine: CoreEngine,
  input: OobWriteRequest,
  context: OobWriteOperationContext,
): Promise<
  | { readOnlyPreview: ServiceResult<OobWriteData> }
  | { transaction: TransactionManifest; recipe: OobWriteRecipe }
> {
  await context.progress?.(0, 3, "Reading the mod's orders of battle");
  const computed = await computeOobWrite(engine, input, context, true);
  const { plan, file, wire, history, data, diagnostics } = computed;
  if (unchanged(computed)) {
    const result = resultFor(context.workspaceId, { ...data, applied: false }, 'unchanged');
    result.diagnostics = diagnostics;
    return { readOnlyPreview: result };
  }
  const workspace = engine.resolver.get(context.workspaceId, context.principal);
  const modRoot = workspace.roots.find((root) => root.kind === 'mod');
  const loadOrder = modRoot?.loadOrder ?? 0;
  const operationId = `oob-${plan.operation}`;
  const changes: Array<{
    relativePath: string;
    content: Buffer;
    operationIds: string[];
    mediaType: string;
  }> = [
    {
      relativePath: plan.path,
      content: plan.bytes,
      operationIds: [operationId],
      mediaType: 'text/plain',
    },
  ];
  if (wire?.changed === true)
    changes.push({
      relativePath: wire.path,
      content: wire.bytes,
      operationIds: [operationId],
      mediaType: 'text/plain',
    });
  const expected = new Map(changes.map((change) => [change.relativePath, change.content]));
  await context.progress?.(1, 3, 'Preparing the order of battle transaction');
  const transaction = await engine.transactions.plan({
    workspaceId: context.workspaceId,
    ...(context.principal === undefined ? {} : { principal: context.principal }),
    operationKind: 'oob-changes',
    operations: [
      {
        id: operationId,
        kind: operationId,
        summary: `${plan.operation} ${plan.kind} ${plan.id}`,
        data: { id: plan.id, kind: plan.kind },
      },
    ],
    changes,
    readDependencies: [file, wire?.changed === true ? history : undefined].flatMap((read) =>
      read === undefined
        ? []
        : [
            {
              rootKind: 'mod' as const,
              loadOrder,
              relativePath: read.relativePath,
              sha256: read.sha256,
            },
          ],
    ),
    validate: (proposed, signal) => {
      signal?.throwIfAborted();
      const matches = [...expected].every(([relativePath, content]) => {
        const bytes = proposed.get(relativePath);
        return bytes !== undefined && bytes !== null && Buffer.from(bytes).equals(content);
      });
      return Promise.resolve({
        diagnostics: matches
          ? []
          : [
              {
                code: 'OOB_WRITE_TRANSACTION_BYTES_MISMATCH',
                severity: 'blocker' as const,
                category: 'validation' as const,
                message: 'Transaction dry-run bytes differ from the planned oob files',
              },
            ],
        checks: [
          {
            id: 'oob-proposed-bytes-match',
            passed: matches,
            message: matches
              ? 'Transaction bytes exactly match the planned oob files'
              : 'Transaction bytes differ from the planned oob files',
          },
        ],
      });
    },
    ...(context.signal === undefined ? {} : { signal: context.signal }),
  });
  await context.progress?.(2, 3, 'Order of battle change prepared for journaled application');
  return { transaction, recipe: { data, diagnostics } };
}

export function completeOobWrite(
  workspaceId: string,
  execution: TransactionExecutionResult,
  recipe: unknown,
): ServiceResult<OobWriteData> {
  const parsed = recipe as OobWriteRecipe;
  const data = oobWriteDataSchema.parse({
    ...parsed.data,
    applied: execution.outcome === 'applied',
  });
  const transaction = execution.transaction;
  const result = resultFor(workspaceId, data, execution.outcome);
  result.status = transaction.validation.passed ? 'ok' : 'blocked';
  result.changedFiles = transaction.appliedFiles.slice(0, MAX_INLINE_PATHS);
  const hard = transaction.diagnostics.filter(
    ({ severity }) => severity === 'error' || severity === 'blocker',
  );
  result.diagnostics = [...hard, ...parsed.diagnostics].slice(0, 20);
  result.artifacts = autonomousResultArtifacts(execution).slice(0, MAX_INLINE_ARTIFACTS);
  result.validation = transaction.validation;
  result.blockers = hard.slice(0, 20).map(({ code, message, details }) => ({
    code,
    message,
    ...(details === undefined ? {} : { details }),
  }));
  return result;
}
