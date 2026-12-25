import { realpath } from 'node:fs/promises';
import path from 'node:path';
import type { CoreEngine } from '../core/engine.js';
import { idleCacheLifetime, type IdleCacheLifetime } from '../core/idle-cache-lifetime.js';
import {
  requireOperationScope,
  resolveOperationWorkspaceForSource,
  type OperationContext,
} from '../core/operation-context.js';
import { emptyServiceResult, ServiceError } from '../core/result.js';
import type { Diagnostic } from '../core/diagnostics.js';
import { toolResult } from '../core/operation-result.js';
import { callHealthTool, HEALTH_ENGINE_TOOLS } from './health-ops.js';
import {
  referenceContextRequestSchema,
  referenceReadRequestSchema,
  referenceSearchRequestSchema,
  sourceLookupRequestSchema,
} from '../schemas/reference.js';
import { ReferenceService, type ReferenceTarget } from './service.js';
import { scriptValidateRequestSchema } from '../schemas/script-validation.js';
import {
  explainErrorRequestSchema,
  modHealthRequestSchema,
  scriptGuardRequestSchema,
} from '../schemas/modder-tools.js';
import {
  errorLogRequestSchema,
  modIndexDataSchema,
  modIndexRequestSchema,
} from '../schemas/mod-tools.js';
import { sourceLookup } from './source-lookup.js';
import { modIndex } from './mod-index.js';
import { listSkills, loadSkill } from './skills.js';
import { skillDataSchema, skillRequestSchema } from '../schemas/skill.js';
import { inspectLocalisation } from '../localisation/inspect.js';
import { checkModCompatibility } from './compat.js';
import { checkPatchCompatibility } from './compat-patch.js';
import {
  compatCheckDataSchema,
  compatCheckRequestSchema,
  type CompatCheckData,
  type CompatCheckRequest,
} from '../schemas/compat.js';
import { inspectIdeas } from '../ideas/inspect.js';
import { ideaInspectDataSchema, ideaInspectRequestSchema } from '../schemas/ideas.js';
import { inspectAssets, inspectSystem, inspectUnits } from '../system/inspect.js';
import {
  assetInspectDataSchema,
  assetInspectRequestSchema,
  systemInspectDataSchema,
  systemInspectRequestSchema,
  unitInspectDataSchema,
  unitInspectRequestSchema,
} from '../schemas/system.js';
import {
  localisationInspectDataSchema,
  localisationInspectRequestSchema,
} from '../schemas/localisation.js';
import type { ResolvedWorkspace } from '../core/workspace.js';
import type { z } from 'zod/v4';

const schemas = {
  'hoi4.reference_search': referenceSearchRequestSchema,
  'hoi4.reference_read': referenceReadRequestSchema,
  'hoi4.reference_context': referenceContextRequestSchema,
  'hoi4.source_lookup': sourceLookupRequestSchema,
  'hoi4.script_validate': scriptValidateRequestSchema,
  'hoi4.error_log': errorLogRequestSchema,
  'hoi4.explain_error': explainErrorRequestSchema,
  'hoi4.mod_health': modHealthRequestSchema,
  'hoi4.script_guard': scriptGuardRequestSchema,
  'hoi4.mod_index': modIndexRequestSchema,
  'hoi4.localisation_inspect': localisationInspectRequestSchema,
  'hoi4.compat_check': compatCheckRequestSchema,
  'hoi4.idea_inspect': ideaInspectRequestSchema,
  'hoi4.system_inspect': systemInspectRequestSchema,
  'hoi4.unit_inspect': unitInspectRequestSchema,
  'hoi4.asset_inspect': assetInspectRequestSchema,
  'hoi4.skill': skillRequestSchema,
} as const;
/** Asset findings players would not notice: uneven frames, sprites the game fills itself, hidden pictures and flags one pixel off. */
const ASSET_INFORMATION = new Set([
  'ASSET_FRAMES_MISMATCH',
  'ASSET_TEXTURE_NONE',
  'ASSET_TEXTURE_EMPTY',
  'ASSET_FLAG_SIZE_CLOSE',
]);
export type ReferenceToolName = keyof typeof schemas;
type DocumentationToolName =
  'hoi4.reference_search' | 'hoi4.reference_read' | 'hoi4.reference_context';
function isDocumentationTool(name: ReferenceToolName): name is DocumentationToolName {
  return (
    name === 'hoi4.reference_search' ||
    name === 'hoi4.reference_read' ||
    name === 'hoi4.reference_context'
  );
}
/** The workspace id of an answer from the documentation alone, and a request for one. */
export const DOCS_WORKSPACE_ID = 'docs';
const FETCH_DOCS_FIX =
  'Run `hoi4-agent-tools-setup --fetch-docs` once to install the HOI4 wiki pages for documentation search';
export function isReferenceTool(name: string): name is ReferenceToolName {
  return Object.hasOwn(schemas, name);
}

interface SharedReferences {
  service: ReferenceService;
  /** These tools scan in the server process, which would otherwise keep every scan until it exits. */
  lifetime: IdleCacheLifetime;
}
const sharedReferences = new WeakMap<CoreEngine, SharedReferences>();

function createSharedReferences(engine: CoreEngine): SharedReferences {
  const { docsRoot, serverCacheReleaseSeconds } = engine.resolver.config();
  const service = new ReferenceService({ docsRoot });
  const release = (): void => {
    service.clearCaches();
    engine.releaseScanCaches();
  };
  return { service, lifetime: idleCacheLifetime(engine, release, serverCacheReleaseSeconds) };
}

/** One authorization and execution contract for both MCP protocol adapters. */
export class ReferenceToolService {
  private readonly references: ReferenceService;
  private readonly lifetime: IdleCacheLifetime;
  constructor(private readonly engine: CoreEngine) {
    const shared = sharedReferences.get(engine) ?? createSharedReferences(engine);
    sharedReferences.set(engine, shared);
    this.references = shared.service;
    this.lifetime = shared.lifetime;
  }

  call(
    name: ReferenceToolName,
    input: unknown,
    context: OperationContext,
    signal?: AbortSignal,
  ): Promise<ReturnType<typeof toolResult>> {
    return this.lifetime.run(() => this.execute(name, input, context, signal));
  }

  private async execute(
    name: ReferenceToolName,
    input: unknown,
    context: OperationContext,
    signal?: AbortSignal,
  ): Promise<ReturnType<typeof toolResult>> {
    requireOperationScope(context, 'hoi4:read');
    const parsed = schemas[name].parse(input);
    if (isDocumentationTool(name) && parsed.workspaceId === DOCS_WORKSPACE_ID) {
      const target = await this.documentationTarget();
      if (target === undefined)
        throw new ServiceError(
          'REFERENCE_DOCUMENTATION_UNAVAILABLE',
          `Documentation without a mod needs the game folder (gameRoot) or the docs pack. ${FETCH_DOCS_FIX}`,
        );
      return this.documentationOnly(name, parsed, target, signal);
    }
    // A validated file names its mod when the client's roots and working directory do not.
    let workspaceId: string;
    try {
      workspaceId = await resolveOperationWorkspaceForSource(
        this.engine,
        context,
        parsed.workspaceId,
        name === 'hoi4.script_validate'
          ? scriptValidateRequestSchema.parse(parsed).path
          : undefined,
        signal,
      );
    } catch (error) {
      // Documentation does not need a mod: with none selected it comes from the game and the pack.
      if (
        !isDocumentationTool(name) ||
        parsed.workspaceId !== 'current' ||
        !(error instanceof ServiceError) ||
        !['WORKSPACE_CONTEXT_NOT_FOUND', 'WORKSPACE_CONTEXT_REQUIRED'].includes(error.code)
      )
        throw error;
      const target = await this.documentationTarget();
      if (target === undefined)
        throw new ServiceError(error.code, `${error.message}. ${FETCH_DOCS_FIX}`, error.details);
      return this.documentationOnly(name, parsed, target, signal);
    }
    // The health tools run in the Rust engine (hoi4-health): one operation per tool, no fallback.
    if (HEALTH_ENGINE_TOOLS.has(name)) {
      if (
        name === 'hoi4.script_validate' &&
        scriptValidateRequestSchema.parse(parsed).closure === true
      )
        await this.engine.resolver.refreshDescriptors(workspaceId, context.principal);
      return toolResult(
        await callHealthTool(
          this.engine,
          name,
          this.engine.resolver.get(workspaceId, context.principal),
          parsed,
          signal,
        ),
        { compact: true },
      );
    }
    const workspace = this.engine.resolver.get(workspaceId, context.principal);
    const data =
      name === 'hoi4.reference_search'
        ? await this.references.searchHits(
            workspace,
            referenceSearchRequestSchema.parse(parsed),
            signal,
          )
        : name === 'hoi4.reference_read'
          ? await this.references.read(workspace, referenceReadRequestSchema.parse(parsed), signal)
          : name === 'hoi4.reference_context'
            ? await this.references.contextHits(
                workspace,
                referenceContextRequestSchema.parse(parsed),
                signal,
              )
            : name === 'hoi4.mod_index'
              ? await modIndex(
                  this.engine,
                  workspaceId,
                  modIndexRequestSchema.parse(parsed),
                  context.principal,
                  signal,
                )
              : name === 'hoi4.idea_inspect'
                ? await inspectIdeas(workspace, ideaInspectRequestSchema.parse(parsed), signal)
                : name === 'hoi4.system_inspect'
                  ? await inspectSystem(workspace, systemInspectRequestSchema.parse(parsed), signal)
                  : name === 'hoi4.asset_inspect'
                    ? await inspectAssets(
                        workspace,
                        assetInspectRequestSchema.parse(parsed),
                        signal,
                      )
                    : name === 'hoi4.unit_inspect'
                      ? await inspectUnits(
                          workspace,
                          unitInspectRequestSchema.parse(parsed),
                          signal,
                        )
                      : name === 'hoi4.compat_check'
                        ? await this.checkCompat(
                            workspace,
                            compatCheckRequestSchema.parse(parsed),
                            context.principal,
                            signal,
                          )
                        : name === 'hoi4.skill'
                          ? await this.skill(workspace, skillRequestSchema.parse(parsed), signal)
                          : name === 'hoi4.localisation_inspect'
                            ? await inspectLocalisation(
                                workspace,
                                localisationInspectRequestSchema.parse(parsed),
                                signal,
                              )
                            : await sourceLookup(
                                this.engine,
                                workspaceId,
                                sourceLookupRequestSchema.parse(parsed),
                                context.principal,
                                signal,
                              );
    const result = emptyServiceResult(workspaceId, data);
    if (isDocumentationTool(name)) result.diagnostics.push(...(await this.wikiHint(data)));
    if (name === 'hoi4.skill') {
      const served = skillDataSchema.parse(data);
      result.code = served.skill === undefined ? 'SKILLS_LISTED' : 'SKILL_LOADED';
      // A skill that differs from the kit version the mod pins is not the shared text.
      result.validation = {
        passed: served.drifted === 0,
        checks: [
          {
            id: 'skill-pinned',
            passed: served.drifted === 0,
            message:
              served.kit === null
                ? 'The mod has no HOI4 Agentic Setup lock, so the skills are served unpinned'
                : served.drifted === 0
                  ? `Every served file matches kit revision ${served.kit.revision}`
                  : `${served.drifted} skills differ from kit revision ${served.kit.revision}`,
          },
        ],
      };
    }
    if (name === 'hoi4.mod_index') {
      const index = modIndexDataSchema.parse(data);
      result.code = index.complete ? 'MOD_INDEXED' : 'MOD_INDEXED_PARTIAL';
    }
    if (name === 'hoi4.idea_inspect') {
      const inspected = ideaInspectDataSchema.parse(data);
      result.code = inspected.audit === undefined ? 'IDEA_INSPECTED' : 'IDEAS_AUDITED';
      // A missing name may be intended (generic leaders), so it is information, not a problem.
      const warnings =
        inspected.audit === undefined
          ? (inspected.inspection?.problems ?? []).filter(({ severity }) => severity === 'warning')
              .length
          : Object.entries(inspected.audit.counts)
              .filter(([code]) => !code.endsWith('_NAME_MISSING'))
              .reduce((sum, [, count]) => sum + count, 0);
      result.validation = {
        passed: warnings === 0,
        checks: [
          {
            id: 'idea-checks',
            passed: warnings === 0,
            message:
              warnings === 0
                ? 'No problems players would see'
                : `${warnings} problems players would see`,
          },
        ],
      };
    }
    if (name === 'hoi4.system_inspect') {
      const inspected = systemInspectDataSchema.parse(data);
      result.code = inspected.audit === undefined ? 'SYSTEM_INSPECTED' : 'SYSTEM_AUDITED';
      // Missing names and undocumented hooks may be intended, so they are information.
      const warnings =
        inspected.audit === undefined
          ? (inspected.inspection?.problems ?? []).filter(({ severity }) => severity === 'warning')
              .length
          : Object.entries(inspected.audit.counts)
              .filter(
                ([code]) =>
                  code !== 'SYSTEM_NAME_MISSING' && code !== 'ON_ACTION_HOOK_UNDOCUMENTED',
              )
              .reduce((sum, [, count]) => sum + count, 0);
      result.validation = {
        passed: warnings === 0,
        checks: [
          {
            id: 'system-checks',
            passed: warnings === 0,
            message:
              warnings === 0
                ? 'No problems players would see'
                : `${warnings} problems players would see`,
          },
        ],
      };
    }
    if (name === 'hoi4.unit_inspect') {
      const inspected = unitInspectDataSchema.parse(data);
      result.code = inspected.audit === undefined ? 'UNIT_INSPECTED' : 'UNIT_AUDITED';
      // A missing name or description may be intended, so it is information.
      const warnings =
        inspected.audit === undefined
          ? (inspected.inspection?.problems ?? []).filter(({ severity }) => severity === 'warning')
              .length
          : Object.entries(inspected.audit.counts)
              .filter(([code]) => code !== 'UNIT_NAME_MISSING')
              .reduce((sum, [, count]) => sum + count, 0);
      result.validation = {
        passed: warnings === 0,
        checks: [
          {
            id: 'unit-checks',
            passed: warnings === 0,
            message:
              warnings === 0
                ? 'No problems players would see'
                : `${warnings} problems players would see`,
          },
        ],
      };
    }
    if (name === 'hoi4.asset_inspect') {
      const inspected = assetInspectDataSchema.parse(data);
      result.code = inspected.audit === undefined ? 'ASSET_INSPECTED' : 'ASSET_AUDITED';
      const warnings =
        inspected.audit === undefined
          ? (inspected.inspection?.problems ?? []).filter(({ severity }) => severity === 'warning')
              .length
          : Object.entries(inspected.audit.counts)
              .filter(([code]) => !ASSET_INFORMATION.has(code))
              .reduce((sum, [, count]) => sum + count, 0);
      result.validation = {
        passed: warnings === 0,
        checks: [
          {
            id: 'asset-checks',
            passed: warnings === 0,
            message:
              warnings === 0
                ? 'No problems players would see'
                : `${warnings} problems players would see`,
          },
        ],
      };
    }
    if (name === 'hoi4.compat_check') {
      const checked = compatCheckDataSchema.parse(data);
      result.code = checked.mode === 'mod' ? 'COMPAT_MOD_CHECKED' : 'COMPAT_PATCH_CHECKED';
      if (checked.mode === 'mod')
        result.validation = {
          passed: checked.verdict === 'no_conflicts',
          checks: [
            {
              id: 'mod-compatibility',
              passed: checked.verdict === 'no_conflicts',
              message: checked.summary,
            },
          ],
        };
    }
    if (name === 'hoi4.localisation_inspect') {
      const inspected = localisationInspectDataSchema.parse(data);
      result.code = 'LOCALISATION_INSPECTED';
      if (inspected.audit !== undefined) {
        // Information (text shown as written on purpose) is not a problem players see.
        const warnings = Object.entries(inspected.audit.counts)
          .filter(
            ([code]) => code !== 'LOC_SCRIPTED_TEXT_LITERAL' && code !== 'LOC_PLACEHOLDER_MISSING',
          )
          .reduce((sum, [, count]) => sum + count, 0);
        result.validation = {
          passed: warnings === 0,
          checks: [
            {
              id: 'localisation-audit',
              passed: warnings === 0,
              message:
                warnings === 0
                  ? 'No localisation problems players would see'
                  : `${warnings} localisation problems players would see`,
            },
          ],
        };
      }
    }
    return toolResult(result, { compact: true });
  }

  /**
   * The documentation alone, for a call with no mod: the installed game's documentation
   * (gameRoot) and the docs pack, read as one workspace that has no mod files.
   */
  private async documentationTarget(): Promise<ReferenceTarget | undefined> {
    const configuredGameRoot = this.engine.resolver.config().gameRoot;
    // The canonical path, as every registered workspace has: the roots are compared by it.
    const gameRoot =
      configuredGameRoot === undefined
        ? undefined
        : await realpath(configuredGameRoot).catch(() => configuredGameRoot);
    const wiki = await this.references.docsPackWiki();
    if (gameRoot === undefined && wiki === undefined) return undefined;
    return {
      modRoot: gameRoot ?? path.dirname(wiki!),
      ...(gameRoot === undefined ? {} : { gameRoot }),
      ...(wiki === undefined ? {} : { wikiRoot: wiki }),
      registration: { kind: 'mod' },
    };
  }

  private async documentationOnly(
    name: DocumentationToolName,
    parsed: unknown,
    target: ReferenceTarget,
    signal?: AbortSignal,
  ): Promise<ReturnType<typeof toolResult>> {
    const data =
      name === 'hoi4.reference_search'
        ? await this.references.searchHits(
            target,
            referenceSearchRequestSchema.parse(parsed),
            signal,
          )
        : name === 'hoi4.reference_read'
          ? await this.references.read(target, referenceReadRequestSchema.parse(parsed), signal)
          : await this.references.contextHits(
              target,
              referenceContextRequestSchema.parse(parsed),
              signal,
            );
    const result = emptyServiceResult(DOCS_WORKSPACE_ID, data);
    result.diagnostics.push(
      {
        code: 'REFERENCE_DOCUMENTATION_ONLY',
        severity: 'info',
        category: 'configuration',
        message:
          'No mod is selected, so this answer comes from the game documentation and the docs pack only',
      },
      ...(await this.wikiHint(data)),
    );
    return toolResult(result, { compact: true });
  }

  /** Name the fix when no wiki was read and no docs pack is installed. */
  private async wikiHint(data: unknown): Promise<Diagnostic[]> {
    const coverage = (data as { coverage?: { wiki?: { unavailable: boolean; included: boolean } } })
      .coverage?.wiki;
    if (
      coverage === undefined ||
      !coverage.unavailable ||
      !coverage.included ||
      !this.references.docsPackConfigured ||
      (await this.references.docsPackWiki()) !== undefined
    )
      return [];
    return [
      {
        code: 'REFERENCE_WIKI_UNAVAILABLE',
        severity: 'info',
        category: 'configuration',
        message: `No HOI4 wiki pages were found. ${FETCH_DOCS_FIX}`,
      },
    ];
  }

  private async skill(
    workspace: ResolvedWorkspace,
    request: z.infer<typeof skillRequestSchema>,
    signal?: AbortSignal,
  ) {
    return request.name === undefined
      ? listSkills(workspace, signal)
      : loadSkill(workspace, { ...request, name: request.name }, signal);
  }

  private async checkCompat(
    workspace: ResolvedWorkspace,
    input: CompatCheckRequest,
    principal: string | undefined,
    signal?: AbortSignal,
  ): Promise<CompatCheckData> {
    return input.mode === 'mod'
      ? checkModCompatibility(this.engine, workspace, input, principal, signal)
      : checkPatchCompatibility(workspace, input, signal);
  }
}
