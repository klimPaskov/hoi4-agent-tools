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

export async function callWriterTool(call: WriterToolCall): Promise<ServiceResult<unknown>> {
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
