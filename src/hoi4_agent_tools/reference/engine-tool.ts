import { callEngineOperation } from '../core/engine-operation.js';
import { operationResultSchema, toolResult } from '../core/operation-result.js';
import type { ServiceResult } from '../core/result.js';
import type { ResolvedWorkspace } from '../core/workspace.js';

/**
 * The tools of `hoi4-reference`, answered by the engine operation `tool.<name>` (ADR 0091
 * amendment of 2026-12-10, decision D-341). The engine returns the `OperationResult` of the tool,
 * code and validation included, and this module only shapes it for MCP. There is no fallback to
 * the TypeScript implementations (ADR 0089): a missing engine is `ENGINE_UNAVAILABLE`.
 */
export const ENGINE_REFERENCE_TOOLS = [
  'hoi4.reference_search',
  'hoi4.reference_read',
  'hoi4.reference_context',
  'hoi4.skill',
  'hoi4.compat_check',
  'hoi4.localisation_inspect',
  'hoi4.idea_inspect',
  'hoi4.system_inspect',
  'hoi4.unit_inspect',
  'hoi4.asset_inspect',
  'hoi4.mod_index',
  'hoi4.source_lookup',
] as const;

export type EngineReferenceTool = (typeof ENGINE_REFERENCE_TOOLS)[number];

const engineTools: ReadonlySet<string> = new Set(ENGINE_REFERENCE_TOOLS);

export function isEngineReferenceTool(name: string): name is EngineReferenceTool {
  return engineTools.has(name);
}

/** The engine operation of a tool: `hoi4.skill` is `tool.skill`. */
export function engineOperationName(name: EngineReferenceTool): string {
  return `tool.${name.slice('hoi4.'.length)}`;
}

/** What the engine needs beyond the checked arguments and the workspace. */
export interface EngineToolContext {
  /** The other mod of `hoi4.compat_check` mode `mod`, resolved and checked by the server. */
  otherWorkspace?: ResolvedWorkspace;
  /** Where a fetched documentation pack lives (the configured `docsRoot`). */
  docsRoot?: string | undefined;
}

/** The longest an analysis of a large mod may take before the call gives up. */
const TOOL_TIMEOUT_MS = 180_000;

export async function callEngineReferenceTool(
  name: EngineReferenceTool,
  args: unknown,
  workspace: ResolvedWorkspace,
  context: EngineToolContext,
  signal?: AbortSignal,
): Promise<ReturnType<typeof toolResult>> {
  const parsed = (args ?? {}) as Record<string, unknown>;
  const body = {
    arguments:
      context.otherWorkspace === undefined
        ? parsed
        : { ...parsed, otherWorkspace: context.otherWorkspace },
    workspace:
      context.docsRoot === undefined ? workspace : { ...workspace, docsRoot: context.docsRoot },
  };
  const { result } = await callEngineOperation({
    op: engineOperationName(name),
    body,
    result: operationResultSchema,
    options: { timeoutMs: TOOL_TIMEOUT_MS, ...(signal === undefined ? {} : { signal }) },
  });
  return toolResult(result as ServiceResult<unknown>, { compact: true });
}

/** What the documentation-only answer reads: the game and the docs pack, no mod files. */
export interface DocumentationTarget {
  modRoot: string;
  gameRoot?: string | undefined;
  wikiRoot?: string | undefined;
  scriptDocsRoot?: string | undefined;
}

/** The workspace the engine reads for a call with no mod, id `docs` (`DOCS_WORKSPACE_ID`). */
export function documentationWorkspace(id: string, target: DocumentationTarget): ResolvedWorkspace {
  return {
    id,
    name: 'documentation',
    registration: {
      id,
      name: 'documentation',
      root: target.modRoot,
      kind: 'mod',
      includeGameDlc: true,
      dependencyRoots: [],
      dependencies: [],
      replacePaths: [],
      roots: {
        localisation: ['localisation', 'localisation_synced'],
        interface: ['interface'],
        gfx: ['gfx'],
        map: ['map'],
        focus: ['common/national_focus'],
        scriptedGui: ['common/scripted_guis'],
        states: ['history/states'],
      },
    },
    roots: [],
    modRoot: target.modRoot,
    ...(target.gameRoot === undefined ? {} : { gameRoot: target.gameRoot }),
    dependencyRoots: [],
    dlcLayers: [],
    artifactRoot: target.modRoot,
    cacheRoot: target.modRoot,
    ...(target.wikiRoot === undefined ? {} : { wikiRoot: target.wikiRoot }),
    ...(target.scriptDocsRoot === undefined ? {} : { scriptDocsRoot: target.scriptDocsRoot }),
    writeEnabled: false,
    workspaceIdentity: id,
    ownerIdentity: id,
  };
}
