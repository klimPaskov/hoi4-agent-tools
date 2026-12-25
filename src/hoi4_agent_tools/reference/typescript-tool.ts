import { realpath } from 'node:fs/promises';
import path from 'node:path';
import type { Diagnostic } from '../core/diagnostics.js';
import type { CoreEngine } from '../core/engine.js';
import {
  requireOperationScope,
  resolveOperationWorkspaceForSource,
  type OperationContext,
} from '../core/operation-context.js';
import { emptyServiceResult, ServiceError, type ServiceResult } from '../core/result.js';
import { inspectIdeas } from '../ideas/inspect.js';
import { inspectLocalisation } from '../localisation/inspect.js';
import { ideaInspectDataSchema, ideaInspectRequestSchema } from '../schemas/ideas.js';
import {
  localisationInspectDataSchema,
  localisationInspectRequestSchema,
} from '../schemas/localisation.js';
import { modIndexDataSchema, modIndexRequestSchema } from '../schemas/mod-tools.js';
import {
  referenceContextRequestSchema,
  referenceReadRequestSchema,
  referenceSearchRequestSchema,
  sourceLookupRequestSchema,
} from '../schemas/reference.js';
import { skillDataSchema, skillRequestSchema } from '../schemas/skill.js';
import {
  assetInspectDataSchema,
  assetInspectRequestSchema,
  systemInspectDataSchema,
  systemInspectRequestSchema,
  unitInspectDataSchema,
  unitInspectRequestSchema,
} from '../schemas/system.js';
import { inspectAssets, inspectSystem, inspectUnits } from '../system/inspect.js';
import { modIndex } from './mod-index.js';
import { ReferenceService, type ReferenceTarget } from './service.js';
import { listSkills, loadSkill } from './skills.js';
import { sourceLookup } from './source-lookup.js';

/**
 * The TypeScript side of the tools of `hoi4-reference`, as `ReferenceToolService` answered them
 * before the engine took over: the same data, code, validation and diagnostics. Only the parity
 * test calls it. It goes away with the TypeScript implementations once the engine is proven.
 */
const schemas = {
  'hoi4.reference_search': referenceSearchRequestSchema,
  'hoi4.reference_read': referenceReadRequestSchema,
  'hoi4.reference_context': referenceContextRequestSchema,
  'hoi4.source_lookup': sourceLookupRequestSchema,
  'hoi4.mod_index': modIndexRequestSchema,
  'hoi4.localisation_inspect': localisationInspectRequestSchema,
  'hoi4.idea_inspect': ideaInspectRequestSchema,
  'hoi4.system_inspect': systemInspectRequestSchema,
  'hoi4.unit_inspect': unitInspectRequestSchema,
  'hoi4.asset_inspect': assetInspectRequestSchema,
  'hoi4.skill': skillRequestSchema,
} as const;

export type TypescriptReferenceTool = keyof typeof schemas;

/** Asset findings players would not notice. */
const ASSET_INFORMATION = new Set([
  'ASSET_FRAMES_MISMATCH',
  'ASSET_TEXTURE_NONE',
  'ASSET_TEXTURE_EMPTY',
  'ASSET_FLAG_SIZE_CLOSE',
]);
const FETCH_DOCS_FIX =
  'Run `hoi4-agent-tools-setup --fetch-docs` once to install the HOI4 wiki pages for documentation search';
const DOCS_WORKSPACE_ID = 'docs';

const services = new WeakMap<CoreEngine, ReferenceService>();

function referencesOf(engine: CoreEngine): ReferenceService {
  let service = services.get(engine);
  if (service === undefined) {
    service = new ReferenceService({ docsRoot: engine.resolver.config().docsRoot });
    services.set(engine, service);
  }
  return service;
}

/** What a call with no mod reads: the installed game's documentation and the docs pack. */
export async function documentationTarget(
  engine: CoreEngine,
): Promise<ReferenceTarget | undefined> {
  const configured = engine.resolver.config().gameRoot;
  const gameRoot =
    configured === undefined ? undefined : await realpath(configured).catch(() => configured);
  const wiki = await referencesOf(engine).docsPackWiki();
  if (gameRoot === undefined && wiki === undefined) return undefined;
  return {
    modRoot: gameRoot ?? path.dirname(wiki!),
    ...(gameRoot === undefined ? {} : { gameRoot }),
    ...(wiki === undefined ? {} : { wikiRoot: wiki }),
    registration: { kind: 'mod' },
  };
}

async function wikiHint(references: ReferenceService, data: unknown): Promise<Diagnostic[]> {
  const coverage = (data as { coverage?: { wiki?: { unavailable: boolean; included: boolean } } })
    .coverage?.wiki;
  if (
    coverage === undefined ||
    !coverage.unavailable ||
    !coverage.included ||
    !references.docsPackConfigured ||
    (await references.docsPackWiki()) !== undefined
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

async function documentationData(
  references: ReferenceService,
  name: TypescriptReferenceTool,
  parsed: unknown,
  target: ReferenceTarget,
  signal?: AbortSignal,
): Promise<unknown> {
  if (name === 'hoi4.reference_search')
    return references.searchHits(target, referenceSearchRequestSchema.parse(parsed), signal);
  if (name === 'hoi4.reference_read')
    return references.read(target, referenceReadRequestSchema.parse(parsed), signal);
  return references.contextHits(target, referenceContextRequestSchema.parse(parsed), signal);
}

export async function typescriptReferenceResult(
  engine: CoreEngine,
  name: TypescriptReferenceTool,
  input: unknown,
  context: OperationContext,
  signal?: AbortSignal,
): Promise<ServiceResult<unknown>> {
  requireOperationScope(context, 'hoi4:read');
  const parsed = schemas[name].parse(input);
  const references = referencesOf(engine);
  const documentation =
    name === 'hoi4.reference_search' ||
    name === 'hoi4.reference_read' ||
    name === 'hoi4.reference_context';
  if (documentation && parsed.workspaceId === DOCS_WORKSPACE_ID) {
    const target = await documentationTarget(engine);
    if (target === undefined)
      throw new ServiceError(
        'REFERENCE_DOCUMENTATION_UNAVAILABLE',
        `Documentation without a mod needs the game folder (gameRoot) or the docs pack. ${FETCH_DOCS_FIX}`,
      );
    const data = await documentationData(references, name, parsed, target, signal);
    const result = emptyServiceResult(DOCS_WORKSPACE_ID, data);
    result.diagnostics.push(
      {
        code: 'REFERENCE_DOCUMENTATION_ONLY',
        severity: 'info',
        category: 'configuration',
        message:
          'No mod is selected, so this answer comes from the game documentation and the docs pack only',
      },
      ...(await wikiHint(references, data)),
    );
    return result;
  }
  const workspaceId = await resolveOperationWorkspaceForSource(
    engine,
    context,
    parsed.workspaceId,
    undefined,
    signal,
  );
  const workspace = engine.resolver.get(workspaceId, context.principal);
  if (documentation) {
    const data = await documentationData(references, name, parsed, workspace, signal);
    const result = emptyServiceResult(workspaceId, data);
    result.diagnostics.push(...(await wikiHint(references, data)));
    return result;
  }
  if (name === 'hoi4.source_lookup')
    return emptyServiceResult(
      workspaceId,
      await sourceLookup(
        engine,
        workspaceId,
        sourceLookupRequestSchema.parse(parsed),
        context.principal,
        signal,
      ),
    );
  if (name === 'hoi4.mod_index') {
    const data = await modIndex(
      engine,
      workspaceId,
      modIndexRequestSchema.parse(parsed),
      context.principal,
      signal,
    );
    const result = emptyServiceResult<unknown>(workspaceId, data);
    result.code = modIndexDataSchema.parse(data).complete ? 'MOD_INDEXED' : 'MOD_INDEXED_PARTIAL';
    return result;
  }
  if (name === 'hoi4.skill') {
    const request = skillRequestSchema.parse(parsed);
    const data =
      request.name === undefined
        ? await listSkills(workspace, signal)
        : await loadSkill(workspace, { ...request, name: request.name }, signal);
    const served = skillDataSchema.parse(data);
    const result = emptyServiceResult<unknown>(workspaceId, data);
    result.code = served.skill === undefined ? 'SKILLS_LISTED' : 'SKILL_LOADED';
    check(
      result,
      'skill-pinned',
      served.drifted === 0,
      served.kit === null
        ? 'The mod has no HOI4 Agentic Setup lock, so the skills are served unpinned'
        : served.drifted === 0
          ? `Every served file matches kit revision ${served.kit.revision}`
          : `${served.drifted} skills differ from kit revision ${served.kit.revision}`,
    );
    return result;
  }
  if (name === 'hoi4.localisation_inspect') {
    const data = await inspectLocalisation(
      workspace,
      localisationInspectRequestSchema.parse(parsed),
      signal,
    );
    const inspected = localisationInspectDataSchema.parse(data);
    const result = emptyServiceResult<unknown>(workspaceId, data);
    result.code = 'LOCALISATION_INSPECTED';
    if (inspected.audit !== undefined) {
      const warnings = countWithout(inspected.audit.counts, (code) =>
        ['LOC_SCRIPTED_TEXT_LITERAL', 'LOC_PLACEHOLDER_MISSING'].includes(code),
      );
      check(
        result,
        'localisation-audit',
        warnings === 0,
        warnings === 0
          ? 'No localisation problems players would see'
          : `${warnings} localisation problems players would see`,
      );
    }
    return result;
  }
  if (name === 'hoi4.idea_inspect') {
    const data = await inspectIdeas(workspace, ideaInspectRequestSchema.parse(parsed), signal);
    const inspected = ideaInspectDataSchema.parse(data);
    const result = emptyServiceResult<unknown>(workspaceId, data);
    result.code = inspected.audit === undefined ? 'IDEA_INSPECTED' : 'IDEAS_AUDITED';
    playerCheck(result, 'idea-checks', inspected, (code) => code.endsWith('_NAME_MISSING'));
    return result;
  }
  if (name === 'hoi4.system_inspect') {
    const data = await inspectSystem(workspace, systemInspectRequestSchema.parse(parsed), signal);
    const inspected = systemInspectDataSchema.parse(data);
    const result = emptyServiceResult<unknown>(workspaceId, data);
    result.code = inspected.audit === undefined ? 'SYSTEM_INSPECTED' : 'SYSTEM_AUDITED';
    playerCheck(
      result,
      'system-checks',
      inspected,
      (code) => code === 'SYSTEM_NAME_MISSING' || code === 'ON_ACTION_HOOK_UNDOCUMENTED',
    );
    return result;
  }
  if (name === 'hoi4.unit_inspect') {
    const data = await inspectUnits(workspace, unitInspectRequestSchema.parse(parsed), signal);
    const inspected = unitInspectDataSchema.parse(data);
    const result = emptyServiceResult<unknown>(workspaceId, data);
    result.code = inspected.audit === undefined ? 'UNIT_INSPECTED' : 'UNIT_AUDITED';
    playerCheck(result, 'unit-checks', inspected, (code) => code === 'UNIT_NAME_MISSING');
    return result;
  }
  const data = await inspectAssets(workspace, assetInspectRequestSchema.parse(parsed), signal);
  const inspected = assetInspectDataSchema.parse(data);
  const result = emptyServiceResult<unknown>(workspaceId, data);
  result.code = inspected.audit === undefined ? 'ASSET_INSPECTED' : 'ASSET_AUDITED';
  playerCheck(result, 'asset-checks', inspected, (code) => ASSET_INFORMATION.has(code));
  return result;
}

function check(result: ServiceResult<unknown>, id: string, passed: boolean, message: string): void {
  result.validation = { passed, checks: [{ id, passed, message }] };
}

function countWithout(
  counts: Readonly<Record<string, number>>,
  information: (code: string) => boolean,
): number {
  return Object.entries(counts)
    .filter(([code]) => !information(code))
    .reduce((sum, [, count]) => sum + count, 0);
}

/** The check of the four definition inspectors: warnings of one definition, or counted codes. */
function playerCheck(
  result: ServiceResult<unknown>,
  id: string,
  inspected: {
    audit?: { counts: Readonly<Record<string, number>> } | undefined;
    inspection?: { problems: readonly { severity: string }[] } | undefined;
  },
  information: (code: string) => boolean,
): void {
  const warnings =
    inspected.audit === undefined
      ? (inspected.inspection?.problems ?? []).filter(({ severity }) => severity === 'warning')
          .length
      : countWithout(inspected.audit.counts, information);
  check(
    result,
    id,
    warnings === 0,
    warnings === 0 ? 'No problems players would see' : `${warnings} problems players would see`,
  );
}
