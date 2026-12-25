import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod/v4';
import type { CoreEngine } from '../core/engine.js';
import { callEngineOperation } from '../core/engine-operation.js';
import type { JobOperations } from '../core/job-executor.js';
import { operationResultSchema, toolResult } from '../core/operation-result.js';
import { ServiceError, type ServiceResult } from '../core/result.js';
import { transactionRootFingerprint } from '../core/transactions.js';
import { PACKAGE_VERSION } from '../version.js';

/**
 * One call of a writer's `tool.<name>` engine operation (packet at5-writers, ADR 0091). The engine
 * plans the edit, checks what it refers to, and previews or writes it in one call, through the
 * journaled rewrite. The server resolves the workspace here and sends it with the arguments, plus
 * the fields the rewrite needs: the journal binding (`rootFingerprint`, `serverStateRoot`,
 * `journalKey`, `principal`), the scan and artifact limits and the package version.
 */
export interface WriterToolCall {
  engine: CoreEngine;
  /** The MCP tool name, for example `hoi4.idea_write`. */
  tool: string;
  input: { apply?: boolean };
  workspaceId: string;
  principal?: string;
  signal?: AbortSignal;
}

const JOURNAL_KEY_FILE = 'journal-hmac.key';

export function engineOperationName(tool: string): string {
  return `tool.${tool.replace(/^hoi4[._]/u, '')}`;
}

export async function engineWriterTool(call: WriterToolCall): Promise<ServiceResult<unknown>> {
  const { engine } = call;
  const workspace = engine.resolver.get(call.workspaceId, call.principal);
  const config = engine.resolver.config();
  const state = engine.resolver.serverState();
  const apply = call.input.apply === true;
  const binding: Record<string, unknown> = {
    rootFingerprint: transactionRootFingerprint(workspace),
    ...(state === undefined ? {} : { serverStateRoot: state.root }),
    ...(apply && state !== undefined
      ? { journalKey: (await readFile(path.join(state.root, JOURNAL_KEY_FILE))).toString('hex') }
      : {}),
    ...(call.principal === undefined ? {} : { principal: call.principal }),
  };
  const answer = await callEngineOperation({
    op: engineOperationName(call.tool),
    body: {
      arguments: call.input,
      workspace: {
        id: workspace.id,
        name: workspace.name,
        modRoot: workspace.modRoot,
        ...(workspace.gameRoot === undefined ? {} : { gameRoot: workspace.gameRoot }),
        dependencyRoots: workspace.dependencyRoots,
        dlcLayers: workspace.dlcLayers,
        artifactRoot: workspace.artifactRoot,
        cacheRoot: workspace.cacheRoot,
        writeEnabled: workspace.writeEnabled,
        workspaceIdentity: workspace.workspaceIdentity,
        ownerIdentity: workspace.ownerIdentity,
        roots: workspace.roots,
        scanLimits: {
          maxFiles: config.scanMaxFiles,
          maxBytes: config.scanMaxBytes,
          maxFileBytes: config.scanMaxFileBytes,
        },
        artifactLimits: {
          maxBytes: config.artifactMaxBytes,
          maxEntries: config.artifactMaxEntries,
          maxSingleBytes: config.artifactMaxSingleBytes,
        },
        toolVersion: PACKAGE_VERSION,
        ...binding,
      },
    },
    result: operationResultSchema,
    // A write is never abandoned half way: the engine finishes it or rolls it back.
    ...(call.signal === undefined || apply ? {} : { options: { signal: call.signal } }),
  });
  const result = answer.result as unknown as ServiceResult<unknown>;
  // A write moves the files under every cached scan of the workspace.
  if (apply && result.changedFiles.length > 0) engine.invalidate(call.workspaceId);
  return result;
}

const wireResult = z.record(z.string(), z.json());

/** The result as the job output: the MCP tool result of the operation's answer. */
export function wireOf(result: ServiceResult<unknown>): z.infer<typeof wireResult> {
  return wireResult.parse(JSON.parse(JSON.stringify(toolResult(result))) as unknown);
}

/** Registers a writer tool whose engine operation previews or writes in one call. */
export function registerEngineWriteJob<Input extends { workspaceId: string; apply?: boolean }>(
  operations: JobOperations,
  engine: CoreEngine,
  tool: string,
  schema: z.ZodType<Input>,
): void {
  operations.registerWrite(tool, schema, async (input, context) => {
    if (input.workspaceId !== 'current' && input.workspaceId !== context.workspaceId)
      throw new ServiceError(
        'JOB_ARGUMENT_SCOPE_MISMATCH',
        'The request workspace does not match the authorized job workspace',
      );
    await context.progress({ completed: 0, total: 2, message: 'Reading the workspace' });
    const result = await callWriterTool({
      engine,
      tool,
      input,
      workspaceId: context.workspaceId,
      ...(context.principal === undefined ? {} : { principal: context.principal }),
      signal: context.signal,
    });
    await context.progress({
      completed: 2,
      total: 2,
      message: input.apply === true ? 'Change complete' : 'Preview ready',
    });
    return { readOnlyPreview: wireOf(result), committed: result.changedFiles.length > 0 };
  });
}

// TEMPORARY parity check: every writer call of the tests is also answered by the TypeScript path.
const OLD: Record<string, [string, string]> = {
  'hoi4.idea_write': ['../ideas/write-operations.js', 'Idea'],
  'hoi4.character_write': ['../characters/write-operations.js', 'Character'],
  'hoi4.decision_write': ['../decision/write-operations.js', 'Decision'],
  'hoi4.doctrine_write': ['../doctrine/write-operations.js', 'Doctrine'],
  'hoi4.common_write': ['../common-write/write-operations.js', 'Common'],
  'hoi4.localisation_write': ['../localisation/write-operations.js', 'Localisation'],
  'hoi4.country_write': ['../country/write-operations.js', 'Country'],
  'hoi4.oob_write': ['../oob/write-operations.js', 'Oob'],
};

function failureOf(error: unknown): Record<string, unknown> {
  if (error instanceof ServiceError)
    return { code: error.code, message: error.message, details: error.details };
  return { thrown: String(error) };
}

function compared(result: ServiceResult<unknown>): Record<string, unknown> {
  const { code, status, data, diagnostics, proposedFiles, changedFiles, validation, blockers } =
    result;
  return { code, status, data, diagnostics, proposedFiles, changedFiles, validation, blockers };
}

function stable(value: unknown): string {
  return JSON.stringify(value, (_key, item: unknown) =>
    item !== null && typeof item === 'object' && !Array.isArray(item)
      ? Object.fromEntries(Object.entries(item).sort(([a], [b]) => (a < b ? -1 : 1)))
      : item,
  );
}

export async function callWriterTool(call: WriterToolCall): Promise<ServiceResult<unknown>> {
  // The benchmark measures the engine alone.
  if (process.env.HOI4_PORT_PARITY === 'off') return engineWriterTool(call);
  const [module, name] = OLD[call.tool]!;
  const old = (await import(module)) as Record<string, (...args: unknown[]) => unknown>;
  const context = {
    workspaceId: call.workspaceId,
    ...(call.principal === undefined ? {} : { principal: call.principal }),
  };
  const apply = call.input.apply === true;
  let expected: Record<string, unknown>;
  let hashes: Array<{ relativePath: string; afterSha256: string | null }> | undefined;
  try {
    if (apply) {
      const prepared = (await old[`prepare${name}Write`]!(call.engine, call.input, context)) as {
        readOnlyPreview?: ServiceResult<unknown>;
        transaction?: {
          validation: { checks: unknown[] };
          files: Array<{ relativePath: string; afterSha256: string | null }>;
        };
        recipe?: { data: Record<string, unknown>; diagnostics?: unknown[] };
      };
      if (prepared.readOnlyPreview !== undefined) expected = compared(prepared.readOnlyPreview);
      else {
        hashes = prepared.transaction!.files;
        expected = { data: { ...prepared.recipe!.data, applied: true } };
        if (prepared.recipe!.diagnostics !== undefined)
          expected.diagnostics = prepared.recipe!.diagnostics;
      }
    } else
      expected = compared(
        (await old[`preview${name}Write`]!(
          call.engine,
          call.input,
          context,
        )) as ServiceResult<unknown>,
      );
  } catch (error) {
    expected = failureOf(error);
  }
  let answer: ServiceResult<unknown> | undefined;
  let thrown: Error | undefined;
  let actual: Record<string, unknown>;
  try {
    answer = await engineWriterTool(call);
    actual =
      hashes === undefined
        ? compared(answer)
        : {
            data: answer.data,
            ...(expected.diagnostics === undefined ? {} : { diagnostics: answer.diagnostics }),
          };
  } catch (error) {
    thrown = error instanceof Error ? error : new Error(String(error));
    actual = failureOf(error);
  }
  const differences: string[] = [];
  const keys = new Set([...Object.keys(expected), ...Object.keys(actual)]);
  for (const key of keys)
    if (stable(expected[key]) !== stable(actual[key]))
      differences.push(`${key}: ts=${stable(expected[key])} engine=${stable(actual[key])}`);
  if (hashes !== undefined && answer !== undefined) {
    const root = call.engine.resolver.get(call.workspaceId, call.principal).modRoot;
    for (const file of hashes) {
      const bytes = await readFile(path.join(root, file.relativePath)).catch(() => undefined);
      const found = bytes === undefined ? null : createHash('sha256').update(bytes).digest('hex');
      if (found !== file.afterSha256) differences.push(`bytes: ${file.relativePath}`);
    }
    const paths = hashes.map((file) => file.relativePath).sort();
    if (stable(paths) !== stable([...answer.changedFiles].sort()))
      differences.push(`changed: ts=${stable(paths)} engine=${stable(answer.changedFiles)}`);
  }
  process.stderr.write(
    `PARITY ${call.tool} apply=${apply} ${stable(actual.code ?? 'applied')} differences=${differences.length}\n${differences.map((line) => `PARITY-DIFF ${call.tool} ${line.slice(0, 1500)}\n`).join('')}`,
  );
  if (differences.length > 0)
    throw new ServiceError('PARITY_MISMATCH', differences.join('\n').slice(0, 4000));
  if (thrown !== undefined) throw thrown;
  return answer!;
}
