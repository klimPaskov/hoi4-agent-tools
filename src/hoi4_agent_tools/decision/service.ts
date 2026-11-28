import { analysisSourceEvidence } from '../core/analysis-evidence.js';
import { publicArtifactLink } from '../core/artifacts.js';
import { canonicalJson, hashCanonical } from '../core/canonical.js';
import type { ConditionScenario } from '../core/condition-model.js';
import type { CoreEngine } from '../core/engine.js';
import { setInlineFilesScanned } from '../core/operation-result.js';
import { emptyServiceResult, ServiceError } from '../core/result.js';
import { buildProposedSourceOverlay } from '../core/source-overlay.js';
import { PACKAGE_VERSION } from '../version.js';
import type { DecisionInspectRequest } from '../schemas/analysis.js';
import { inspectDecisionAi } from './ai.js';
import { inspectDecisionOnEngine } from './engine-inspect.js';

export interface DecisionServiceInput extends DecisionInspectRequest {
  principal?: string;
  signal?: AbortSignal;
}

/** Authorized, read-only decision operation over the shared source scanner. */
export class DecisionAnalyzer {
  constructor(private readonly engine: CoreEngine) {}

  async inspect(input: DecisionServiceInput) {
    const workspace = this.engine.resolver.get(input.workspaceId, input.principal);
    if (input.refresh) this.engine.invalidate(input.workspaceId);
    const before = await this.engine.scan(input.workspaceId, {}, input.principal, input.signal);
    if (input.expectedRevision !== undefined && before.revision !== input.expectedRevision)
      throw new ServiceError(
        'DECISION_SOURCE_STALE',
        'Decision source revision changed since selection',
        {
          expectedRevision: input.expectedRevision,
          observedRevision: before.revision,
        },
      );
    if (input.mode !== 'inventory' && input.id === undefined)
      throw new ServiceError('DECISION_ID_REQUIRED', 'Decision analysis requires an identifier');
    if (input.mode !== 'inventory' && input.scenarios.length === 0)
      throw new ServiceError('DECISION_SCENARIOS_REQUIRED', 'Decision analysis requires scenarios');
    if (input.mode === 'compare' && input.proposedSources === undefined)
      throw new ServiceError(
        'DECISION_PROPOSAL_REQUIRED',
        'Decision comparison requires proposed sources',
      );
    if (input.mode !== 'compare' && input.proposedSources !== undefined)
      throw new ServiceError('DECISION_PROPOSAL_MODE', 'Proposed sources require compare mode');
    const overlay =
      input.proposedSources === undefined
        ? undefined
        : buildProposedSourceOverlay(before, workspace, input.proposedSources);
    const scenarios: ConditionScenario[] = input.scenarios.map((scenario) => ({
      id: scenario.id,
      state: scenario.state,
      ...(scenario.actor === undefined ? {} : { actor: scenario.actor }),
      ...(scenario.date === undefined ? {} : { date: scenario.date }),
      ...(scenario.flags === undefined ? {} : { flags: scenario.flags }),
      ...(scenario.eventTargets === undefined ? {} : { eventTargets: scenario.eventTargets }),
      ...(scenario.candidateOverrides === undefined
        ? {}
        : { candidateOverrides: scenario.candidateOverrides }),
      ...(scenario.closedFlags === undefined ? {} : { closedFlags: scenario.closedFlags }),
      ...(scenario.scopes === undefined
        ? {}
        : {
            scopes: Object.fromEntries(
              Object.entries(scenario.scopes).map(([key, binding]) => [
                key,
                {
                  id: binding.id,
                  state: binding.state,
                  ...(binding.type === undefined ? {} : { type: binding.type }),
                  ...(binding.actor === undefined ? {} : { actor: binding.actor }),
                  ...(binding.flags === undefined ? {} : { flags: binding.flags }),
                  ...(binding.eventTargets === undefined
                    ? {}
                    : { eventTargets: binding.eventTargets }),
                  ...(binding.weight === undefined ? {} : { weight: binding.weight }),
                },
              ]),
            ),
          }),
    }));
    const answer = await inspectDecisionOnEngine({
      mode: input.mode,
      id: input.id,
      scenarios: input.scenarios,
      baseline: before,
      overlay,
      expectedRevision: undefined,
      signal: input.signal,
    });
    const { analysis } = answer;
    const ai =
      input.mode === 'inventory'
        ? undefined
        : await inspectDecisionAi(
            this.engine,
            before,
            input.id!,
            scenarios,
            overlay,
            answer.aiSubjects ?? { baseline: null, proposed: null },
            input.principal,
            input.signal,
          );
    const { sourceComplete } = answer;
    const complete =
      sourceComplete &&
      (ai === undefined ||
        ('status' in ai &&
          ai.status === 'complete' &&
          !('proposedUnresolved' in ai) &&
          !('baselineUnresolved' in ai)));
    const report = {
      schemaVersion: 'decision-analysis.v1',
      mode: input.mode,
      sourceRevision: before.revision,
      ...(overlay === undefined ? {} : { proposedRevision: overlay.snapshot.revision }),
      ...(input.id === undefined ? {} : { id: input.id }),
      ...(overlay === undefined ? {} : { proposedChanges: overlay.changes }),
      analysis,
      ...(ai === undefined ? {} : { ai }),
    };
    const reportHash = hashCanonical(report);
    const provenanceSources = analysisSourceEvidence(before, overlay?.snapshot);
    const artifact = await this.engine.artifacts.putChunked(
      workspace,
      `decision-${reportHash.slice(0, 24)}.json`,
      'application/json',
      `${canonicalJson(report)}\n`,
      {
        kind: 'decision-analysis',
        toolVersion: PACKAGE_VERSION,
        schemaVersion: 'decision-analysis.v1',
        sourceHashes: provenanceSources.sourceHashes,
        metadata: {
          beforeRevision: before.revision,
          ...(overlay === undefined ? {} : { afterRevision: overlay.snapshot.revision }),
          sourceInventory: provenanceSources.inventory,
        },
      },
      'Revision-pinned decision inventory or declared-scenario evidence',
      input.signal,
    );
    const result = emptyServiceResult(input.workspaceId, {
      mode: input.mode,
      sourceRevision: before.revision,
      ...(overlay === undefined ? {} : { proposedRevision: overlay.snapshot.revision }),
      reportHash,
      complete,
      decisions: answer.decisions,
      categories: answer.categories,
      overrides: answer.overrides,
      scenarios: input.mode === 'inventory' ? 0 : input.scenarios.length,
      // A scoped inventory answers inline: the decisions of that category or the one decision.
      ...(answer.decisionIds === undefined
        ? {}
        : {
            decisionIds: answer.decisionIds,
            decisionIdsTruncated: answer.decisionIdsTruncated ?? false,
          }),
      unresolvedDefinitions: answer.unresolvedDefinitions,
      ...(answer.unresolvedSample === undefined
        ? {}
        : { unresolvedSample: answer.unresolvedSample }),
      // The gate outcome of each scenario answers most inspections without the report.
      ...(answer.outcomes === undefined ? {} : { outcomes: answer.outcomes }),
    });
    result.code = complete ? 'DECISION_ANALYZED' : 'DECISION_ANALYZED_PARTIAL';
    result.artifacts = [publicArtifactLink(artifact)];
    result.proposedFiles = overlay?.changes.map(({ path }) => path).slice(0, 64) ?? [];
    // A decision's own files answer an inspection; an inventory spans the workspace (#66).
    setInlineFilesScanned(
      result,
      input.mode === 'inventory'
        ? before.files.map(({ displayPath }) => displayPath)
        : (answer.filesScanned ?? []),
    );
    result.validation = {
      passed: complete,
      checks: [
        {
          id: 'decision-coverage',
          passed: complete,
          message: complete
            ? 'Decision evidence is complete under the declared scenarios'
            : 'Decision evidence contains a missing definition, unbound scenario input, or unsupported source path; inspect the linked report',
        },
      ],
    };
    return result;
  }
}
