// Copy of src/hoi4_agent_tools/probability/service.ts as it is on main, only the import paths changed:
// the TypeScript probability service
// for the comparison with the engine. It goes away with the parity tests.
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import {
  canonicalJson,
  compareCodeUnits,
  hashCanonical,
} from '../../src/hoi4_agent_tools/core/canonical.js';
import { ClausewitzEvaluationDefinitions } from '../../src/hoi4_agent_tools/core/clausewitz-evaluation.js';
import {
  probabilityDomainScanPatterns,
  probabilitySharedDefinitionPatterns,
} from '../../src/hoi4_agent_tools/core/domain-scan-patterns.js';
import type { Diagnostic } from '../../src/hoi4_agent_tools/core/diagnostics.js';
import type { CoreEngine, ScanSnapshot } from '../../src/hoi4_agent_tools/core/engine.js';
import type { ArtifactLink } from '../../src/hoi4_agent_tools/core/result.js';
import { publicArtifactLink } from '../../src/hoi4_agent_tools/core/artifacts.js';
import { ServiceError } from '../../src/hoi4_agent_tools/core/result.js';
import { PACKAGE_VERSION } from '../../src/hoi4_agent_tools/version.js';
import { probabilityAnalysisResultSchema } from '../../src/hoi4_agent_tools/schemas/probability.js';
import {
  probabilityAdapter,
  probabilityAdapters,
} from '../../src/hoi4_agent_tools/probability/adapters.js';
import { compareProbabilityResults } from '../../src/hoi4_agent_tools/probability/compare.js';
import {
  evaluateExactCandidates,
  evaluateSurfaceScenarios,
  type ExactCandidateEvaluation,
} from '../../src/hoi4_agent_tools/probability/evaluation.js';
import {
  VERIFIED_GAME_CHECKSUM,
  VERIFIED_GAME_RAW_VERSION,
  VERIFIED_GAME_VERSION,
} from '../../src/hoi4_agent_tools/probability/model.js';
import type {
  AdapterDescriptor,
  CandidateAnalysis,
  ComparisonSummary,
  CustomWeightedPoolManifest,
  GameVersionVerification,
  ProbabilityAdapterId,
  ProbabilityAcceptanceBand,
  ProbabilityAnalysisResult,
  ProbabilityDiagnosticThresholds,
  ProbabilityMetric,
  ProbabilitySamplingMethod,
  ProbabilityScenarioSet,
  ProbabilitySourceInput,
  ProbabilityUnresolved,
  SequenceSummary,
  SimulationSummary,
  WeightedSurface,
} from '../../src/hoi4_agent_tools/probability/model.js';
import {
  renderProbabilityResult,
  type ProbabilityVisual,
} from '../../src/hoi4_agent_tools/probability/render.js';
import {
  analyzeSequence,
  evaluateCustomPoolPoint,
} from '../../src/hoi4_agent_tools/probability/sequence.js';
import { simulateSurface } from '../../src/hoi4_agent_tools/probability/simulation.js';
import { Rational } from '../../src/hoi4_agent_tools/probability/rational.js';
import {
  discoverWeightedSurface,
  inventoryWeightedSurfaces,
  type WeightedSurfaceInventory,
  type WeightedSurfaceInventoryEntry,
} from '../../src/hoi4_agent_tools/probability/source-analysis.js';
import { sweepSurface, type SweepRequest } from '../../src/hoi4_agent_tools/probability/sweep.js';

export interface ProbabilityServiceContext {
  workspaceId: string;
  principal?: string;
  signal?: AbortSignal;
  refresh?: boolean;
}

export interface ProbabilityAnalysisRequest extends ProbabilityServiceContext {
  adapter?: ProbabilityAdapterId;
  source?: ProbabilitySourceInput;
  customPoolManifest?: CustomWeightedPoolManifest;
  scenarioSet: ProbabilityScenarioSet;
  candidatePool?: string[];
  horizonDays?: number;
  metrics?: ProbabilityMetric[];
  acceptanceBands?: ProbabilityAcceptanceBand[];
  diagnosticThresholds?: ProbabilityDiagnosticThresholds;
  outputs?: Array<'json' | ProbabilityVisual>;
}

export interface ProbabilitySweepRequest extends ProbabilityAnalysisRequest {
  sweep: SweepRequest;
}

export interface ProbabilitySimulationRequest extends ProbabilityAnalysisRequest {
  samples: number;
  seed: number;
  confidenceLevel: number;
  samplingMethod?: ProbabilitySamplingMethod;
}

export interface ProbabilitySequenceRequest extends ProbabilityServiceContext {
  scenarioSet: ProbabilityScenarioSet;
  customPoolManifest: CustomWeightedPoolManifest;
  horizonDays: number;
  maxSteps: number;
  samples: number;
  seed: number;
  confidenceLevel: number;
  acceptanceBands?: ProbabilityAcceptanceBand[];
  diagnosticThresholds?: ProbabilityDiagnosticThresholds;
  outputs?: Array<'json' | ProbabilityVisual>;
}

export interface ProbabilityCompareRequest extends ProbabilityServiceContext {
  adapter?: ProbabilityAdapterId;
  before?: ProbabilitySourceInput;
  after?: ProbabilitySourceInput;
  beforeManifest?: CustomWeightedPoolManifest;
  afterManifest?: CustomWeightedPoolManifest;
  scenarioSet: ProbabilityScenarioSet;
  candidatePool?: string[];
  horizonDays?: number;
  acceptanceBands?: ProbabilityAcceptanceBand[];
  diagnosticThresholds?: ProbabilityDiagnosticThresholds;
  outputs?: Array<'json' | ProbabilityVisual>;
}

export interface ProbabilityRenderRequest extends ProbabilityServiceContext {
  analysisId: string;
  expectedScenarioHash?: string;
  outputs: ProbabilityVisual[];
  includeHtml: boolean;
  filter?: {
    scenarioIds?: string[];
    candidateIds?: string[];
    diagnosticSeverities?: Array<'info' | 'warning' | 'error' | 'blocker'>;
    sourcePaths?: string[];
    metrics?: ProbabilityMetric[];
    offset: number;
    limit: number;
  };
}

export interface ProbabilityInspectResult {
  adapters: AdapterDescriptor[];
  surface?: {
    id: string;
    adapter: AdapterDescriptor;
    poolComplete: boolean;
    sourceRevision: string;
    sourceHash: string;
    gameVersionVerification: GameVersionVerification;
    candidateCount: number;
    candidates: Array<{
      id: string;
      sourceKind: string;
      provenance: WeightedSurface['candidates'][number]['provenance'];
      hasEligibility: boolean;
      hasWeightBlock: boolean;
      requiredInputs: string[];
      referencedProvenance: WeightedSurface['candidates'][number]['provenance'];
      analysisSupport:
        | 'exact'
        | 'score_only'
        | 'requires_scenario'
        | 'requires_complete_pool'
        | 'unresolved_source';
    }>;
    requiredInputs: string[];
    unsupported: ProbabilityUnresolved[];
  };
  discovery?: {
    requestedAdapter?: ProbabilityAdapterId;
    reason:
      | 'source_inventory'
      | 'requested_adapter_empty'
      | 'identifier_not_found'
      | 'candidate_pool_not_found'
      | 'no_weighted_surfaces';
    sourceRevision: string;
    sourceHash: string;
    availableAdapters: WeightedSurfaceInventoryEntry[];
    suggestedAdapter?: ProbabilityAdapterId;
    exampleCandidateIds: string[];
  };
  artifacts: ArtifactLink[];
  filesScanned: string[];
}

function missingScenarioInputs(unresolved: readonly ProbabilityUnresolved[]): string[] {
  return [
    ...new Set(
      unresolved.flatMap(({ code, path, details }) => {
        if (typeof details?.scenarioInput === 'string') return [details.scenarioInput];
        if (code === 'VALUE_UNRESOLVED' && path !== undefined && !/^(?:@|constant:)/u.test(path))
          return [path];
        if (
          path !== undefined &&
          (code === 'FOCUS_EXTERNAL_FACTORS_UNDECLARED' ||
            code === 'TECHNOLOGY_EXTERNAL_FACTORS_UNDECLARED')
        )
          return [path];
        return [];
      }),
    ),
  ].sort(compareCodeUnits);
}

function blockingInspectionUnresolved(
  candidate: ExactCandidateEvaluation,
): ProbabilityUnresolved[] {
  if (candidate.eligibility === 'false') return [];
  if (candidate.eligibility === 'unresolved')
    return [...candidate.eligibilityUnresolved, ...candidate.externalUnresolved];
  return [...candidate.valueUnresolved, ...candidate.externalUnresolved];
}

interface AnalyzerState {
  byId: Map<string, ProbabilityAnalysisResult>;
  byCacheKey: Map<string, ProbabilityAnalysisResult>;
}

const states = new WeakMap<CoreEngine, AnalyzerState>();
const ANALYSIS_CACHE_ENTRIES = 16;

function resolveSourceBackedAdapter(
  snapshot: ScanSnapshot,
  source: ProbabilitySourceInput,
  candidatePool: readonly string[],
  requested?: ProbabilityAdapterId,
): ProbabilityAdapterId {
  if (requested !== undefined && requested !== 'custom_weighted_pool') {
    try {
      discoverWeightedSurface(snapshot, requested, source, candidatePool);
      return requested;
    } catch (error) {
      if (
        !(error instanceof ServiceError) ||
        (error.code !== 'PROBABILITY_SURFACE_EMPTY' &&
          error.code !== 'PROBABILITY_IDENTIFIER_NOT_FOUND')
      )
        throw error;
      // An explicit adapter is honoured or refused. Running another one would answer a
      // different question than the one asked.
      const alternatives = inventoryWeightedSurfaces(
        snapshot,
        source,
        candidatePool,
      ).adapters.filter(({ candidateCount }) => candidateCount > 0);
      throw new ServiceError(
        error.code,
        `Adapter ${requested} found no matching weighted blocks in this source${
          alternatives.length === 0
            ? ''
            : `; adapters with weighted blocks here: ${alternatives.map(({ adapterId }) => adapterId).join(', ')}`
        }`,
        { requestedAdapter: requested, source, candidatePool, availableAdapters: alternatives },
      );
    }
  }
  const inventory = inventoryWeightedSurfaces(snapshot, source, candidatePool);
  const viable = inventory.adapters
    .filter(
      ({ candidateCount, identifierMatchCount, candidatePoolMatchCount }) =>
        candidateCount > 0 &&
        (source.identifier === undefined || identifierMatchCount > 0) &&
        (candidatePool.length === 0 || candidatePoolMatchCount > 0),
    )
    .sort(
      (left, right) =>
        right.identifierMatchCount - left.identifierMatchCount ||
        right.candidatePoolMatchCount - left.candidatePoolMatchCount ||
        right.candidateCount - left.candidateCount ||
        compareCodeUnits(left.adapterId, right.adapterId),
    );
  if (viable.length === 1) return viable[0]!.adapterId;
  if (viable.length === 0)
    throw new ServiceError('PROBABILITY_SURFACE_EMPTY', 'No weighted blocks matched this request', {
      requestedAdapter: requested,
      source,
      candidatePool,
      availableAdapters: inventory.adapters.filter(({ candidateCount }) => candidateCount > 0),
    });
  throw new ServiceError(
    'PROBABILITY_ADAPTER_AMBIGUOUS',
    'Several weighted adapters match this source; select one adapter or narrow the source by identifier or line',
    {
      requestedAdapter: requested,
      source,
      matchingAdapters: viable,
    },
  );
}

function analyzerState(engine: CoreEngine): AnalyzerState {
  let state = states.get(engine);
  if (state === undefined) {
    state = { byId: new Map(), byCacheKey: new Map() };
    states.set(engine, state);
  }
  return state;
}

function rememberAnalysis(state: AnalyzerState, result: ProbabilityAnalysisResult): void {
  const replacedByCacheKey = state.byCacheKey.get(result.metadata.cacheKey);
  if (replacedByCacheKey !== undefined) state.byId.delete(replacedByCacheKey.analysisId);
  state.byId.delete(result.analysisId);
  state.byCacheKey.delete(result.metadata.cacheKey);
  state.byId.set(result.analysisId, result);
  state.byCacheKey.set(result.metadata.cacheKey, result);
  while (state.byId.size > ANALYSIS_CACHE_ENTRIES) {
    const oldest = state.byId.entries().next().value;
    if (oldest === undefined) break;
    state.byId.delete(oldest[0]);
    if (state.byCacheKey.get(oldest[1].metadata.cacheKey) === oldest[1])
      state.byCacheKey.delete(oldest[1].metadata.cacheKey);
  }
}

const DEFAULT_DIAGNOSTIC_THRESHOLDS: Required<ProbabilityDiagnosticThresholds> = {
  dominantProbability: 0.9,
  dominantScenarioPrevalence: 0.8,
  starvedProbability: 0.01,
  negligibleCumulativeChance: 0.01,
  extremeGrowthRatio: 1_000,
  thresholdCliffDelta: 0.5,
  rareOutcomeMinimumObservations: 20,
};

function resolvedThresholds(
  values: ProbabilityDiagnosticThresholds | undefined,
): Required<ProbabilityDiagnosticThresholds> {
  return { ...DEFAULT_DIAGNOSTIC_THRESHOLDS, ...values };
}

function candidateMetric(
  candidate: ProbabilityAnalysisResult['scenarios'][number]['candidates'][number] | undefined,
  metric: ProbabilityAcceptanceBand['metric'],
): number | undefined {
  if (candidate === undefined) return undefined;
  if (metric === 'conditional_probability') return candidate.conditionalProbability ?? undefined;
  if (metric === 'cumulative_chance') return candidate.cumulativeChance;
  if (metric === 'effective_mtth_days') return candidate.effectiveMtthDays;
  return typeof candidate.rawValue === 'object' && candidate.rawValue !== null
    ? candidate.rawValue.value
    : undefined;
}

function insideBand(value: number, band: ProbabilityAcceptanceBand): boolean {
  return (
    (band.min === undefined || value >= band.min) && (band.max === undefined || value <= band.max)
  );
}

function filterCandidateMetrics(
  candidate: CandidateAnalysis,
  metrics: ReadonlySet<ProbabilityMetric>,
): CandidateAnalysis {
  if (metrics.size === 0) return candidate;
  const {
    rawValue: _rawValue,
    rawInterval: _rawInterval,
    conditionalProbability: _conditionalProbability,
    exactConditionalProbability: _exactConditionalProbability,
    pathProbability: _pathProbability,
    exactPathProbability: _exactPathProbability,
    pathProbabilityInterval: _pathProbabilityInterval,
    conditionalProbabilityInterval: _conditionalProbabilityInterval,
    confidenceInterval: _confidenceInterval,
    sampledFrequency: _sampledFrequency,
    effectiveMtthDays: _effectiveMtthDays,
    timingModel: _timingModel,
    timingQuantilesDays: _timingQuantilesDays,
    timingQuantileIntervals: _timingQuantileIntervals,
    timingSampleCount: _timingSampleCount,
    timingEvaluations: _timingEvaluations,
    timingReservoirCapacity: _timingReservoirCapacity,
    timingMethod: _timingMethod,
    timingConfidenceMethod: _timingConfidenceMethod,
    cumulativeChance: _cumulativeChance,
    cumulativeChanceInterval: _cumulativeChanceInterval,
    ...base
  } = candidate;
  return {
    ...base,
    ...(metrics.has('raw_value')
      ? {
          ...(candidate.rawValue === undefined ? {} : { rawValue: candidate.rawValue }),
          ...(candidate.rawInterval === undefined ? {} : { rawInterval: candidate.rawInterval }),
        }
      : {}),
    ...(metrics.has('conditional_probability')
      ? {
          ...(candidate.conditionalProbability === undefined
            ? {}
            : { conditionalProbability: candidate.conditionalProbability }),
          ...(candidate.exactConditionalProbability === undefined
            ? {}
            : { exactConditionalProbability: candidate.exactConditionalProbability }),
          ...(candidate.pathProbability === undefined
            ? {}
            : { pathProbability: candidate.pathProbability }),
          ...(candidate.exactPathProbability === undefined
            ? {}
            : { exactPathProbability: candidate.exactPathProbability }),
          ...(candidate.pathProbabilityInterval === undefined
            ? {}
            : { pathProbabilityInterval: candidate.pathProbabilityInterval }),
          ...(candidate.conditionalProbabilityInterval === undefined
            ? {}
            : { conditionalProbabilityInterval: candidate.conditionalProbabilityInterval }),
          ...(candidate.confidenceInterval === undefined
            ? {}
            : { confidenceInterval: candidate.confidenceInterval }),
          ...(candidate.sampledFrequency === undefined
            ? {}
            : { sampledFrequency: candidate.sampledFrequency }),
        }
      : {}),
    ...(metrics.has('effective_mtth_days')
      ? {
          ...(candidate.effectiveMtthDays === undefined
            ? {}
            : { effectiveMtthDays: candidate.effectiveMtthDays }),
          ...(candidate.timingModel === undefined ? {} : { timingModel: candidate.timingModel }),
          ...(candidate.timingQuantilesDays === undefined
            ? {}
            : { timingQuantilesDays: candidate.timingQuantilesDays }),
          ...(candidate.timingQuantileIntervals === undefined
            ? {}
            : { timingQuantileIntervals: candidate.timingQuantileIntervals }),
          ...(candidate.timingSampleCount === undefined
            ? {}
            : { timingSampleCount: candidate.timingSampleCount }),
          ...(candidate.timingEvaluations === undefined
            ? {}
            : { timingEvaluations: candidate.timingEvaluations }),
          ...(candidate.timingReservoirCapacity === undefined
            ? {}
            : { timingReservoirCapacity: candidate.timingReservoirCapacity }),
          ...(candidate.timingMethod === undefined ? {} : { timingMethod: candidate.timingMethod }),
          ...(candidate.timingConfidenceMethod === undefined
            ? {}
            : { timingConfidenceMethod: candidate.timingConfidenceMethod }),
        }
      : {}),
    ...(metrics.has('cumulative_chance')
      ? {
          ...(candidate.cumulativeChance === undefined
            ? {}
            : { cumulativeChance: candidate.cumulativeChance }),
          ...(candidate.cumulativeChanceInterval === undefined
            ? {}
            : { cumulativeChanceInterval: candidate.cumulativeChanceInterval }),
        }
      : {}),
  };
}

/** A requested metric that no candidate carries gets a reason instead of a silent null. */
function unmetMetricDiagnostics(
  scenarios: ProbabilityAnalysisResult['scenarios'],
  surface: WeightedSurface,
  requested: readonly ProbabilityMetric[] | undefined,
): Diagnostic[] {
  const output: Diagnostic[] = [];
  const candidates = scenarios.flatMap((scenario) => scenario.candidates);
  const timed = surface.adapter.id === 'event_mean_time_to_happen';
  const pending =
    candidates.some(({ eligibility }) => eligibility === 'unresolved') ||
    scenarios.some(({ unresolved }) => unresolved.length > 0);
  const reasonFor = (metric: ProbabilityMetric): string | undefined => {
    if (
      candidates.some((candidate) => {
        if (metric === 'conditional_probability')
          return (
            candidate.conditionalProbability !== undefined &&
            candidate.conditionalProbability !== null
          );
        if (metric === 'cumulative_chance') return candidate.cumulativeChance !== undefined;
        if (metric === 'effective_mtth_days') return candidate.effectiveMtthDays !== undefined;
        return candidate.rawValue !== undefined && candidate.rawValue !== null;
      })
    )
      return undefined;
    if (metric === 'conditional_probability') {
      if (surface.adapter.selectionRule === 'score_only')
        return `${surface.adapter.id} is score-only, so its weights are not normalized into probabilities`;
      if (timed)
        return 'a mean time to happen is a timing model with no categorical probability; use cumulative_chance with horizonDays';
      if (!surface.poolComplete && surface.adapter.completePoolRequired)
        return 'the candidate pool is not proven complete';
    }
    if (metric === 'cumulative_chance' || metric === 'effective_mtth_days') {
      if (!timed) return `${surface.adapter.id} has no timing model`;
      if (
        metric === 'cumulative_chance' &&
        scenarios.every(({ horizonDays }) => horizonDays === undefined)
      )
        return 'cumulative_chance needs horizonDays, the number of days to accumulate over';
    }
    return pending
      ? 'a condition or value in the source needs a scenario fact that was not declared (see missingInputs)'
      : 'the adapter did not produce this metric for the evaluated candidates';
  };
  for (const metric of requested ?? []) {
    const reason = reasonFor(metric);
    if (reason !== undefined)
      output.push({
        code: 'PROBABILITY_METRIC_NOT_COMPUTED',
        severity: 'warning',
        category: 'validation',
        message: `${metric} was requested but not computed: ${reason}`,
        details: { metric, adapterId: surface.adapter.id },
      });
  }
  return output;
}

function diagnosticsFor(
  scenarios: ProbabilityAnalysisResult['scenarios'],
  surface: WeightedSurface,
  extra: {
    sweep?: NonNullable<ProbabilityAnalysisResult['sweep']>;
    simulation?: SimulationSummary[];
    acceptanceBands?: ProbabilityAcceptanceBand[];
    diagnosticThresholds?: ProbabilityDiagnosticThresholds;
    unresolved?: ProbabilityUnresolved[];
    requestedMetrics?: readonly ProbabilityMetric[];
  } = {},
): Diagnostic[] {
  const diagnostics: Diagnostic[] = [
    ...unmetMetricDiagnostics(scenarios, surface, extra.requestedMetrics),
  ];
  const thresholds = resolvedThresholds(extra.diagnosticThresholds);
  if (!surface.poolComplete && surface.adapter.completePoolRequired)
    diagnostics.push({
      code: 'PROBABILITY_CANDIDATE_POOL_INCOMPLETE',
      severity: 'warning',
      category: 'validation',
      message:
        'The complete candidate pool is not proven, so normalized probabilities are withheld',
      details: { adapterId: surface.adapter.id, candidatesFound: surface.candidates.length },
    });
  if (
    surface.adapter.id === 'event_option_ai_chance' &&
    surface.candidates.length > 0 &&
    surface.candidates.every(({ eligibilityBlock }) => eligibilityBlock !== undefined)
  )
    diagnostics.push({
      code: 'EVENT_OPTION_FALLBACK_NOT_PROVEN',
      severity: 'warning',
      category: 'validation',
      message: 'Every discovered option is gated; no unconditional AI fallback option is proven',
    });
  for (const scenario of scenarios) {
    const probabilities = scenario.candidates.flatMap(({ conditionalProbability }) =>
      conditionalProbability === undefined || conditionalProbability === null
        ? []
        : [conditionalProbability],
    );
    if (probabilities.some((probability) => probability >= thresholds.dominantProbability))
      diagnostics.push({
        code: 'PROBABILITY_DOMINANT_OUTCOME',
        severity: 'warning',
        category: 'design',
        message: `Scenario ${scenario.id} has an outcome at or above the configured dominance threshold`,
        details: { scenarioId: scenario.id, maximum: Math.max(...probabilities) },
      });
    for (const candidate of scenario.candidates) {
      if (
        candidate.eligibility === 'true' &&
        candidate.conditionalProbability !== undefined &&
        candidate.conditionalProbability !== null &&
        candidate.conditionalProbability <= thresholds.starvedProbability
      )
        diagnostics.push({
          code: 'PROBABILITY_STARVED_OUTCOME',
          severity: 'warning',
          category: 'design',
          message: `${candidate.id} is eligible but at or below the configured starvation threshold in ${scenario.id}`,
          ...(candidate.provenance[0]?.location === undefined
            ? {}
            : { location: candidate.provenance[0].location }),
          details: { scenarioId: scenario.id, candidateId: candidate.id },
        });
      if (
        surface.adapter.id === 'event_option_ai_chance' &&
        candidate.conditionalProbability !== undefined &&
        candidate.conditionalProbability !== null &&
        candidate.conditionalProbability > 0 &&
        candidate.conditionalProbability < 0.01
      )
        diagnostics.push({
          code: 'EVENT_OPTION_D100_QUANTIZATION_RISK',
          severity: 'warning',
          category: 'design',
          message: `${candidate.id} is below one percent; verified event-option runtime selection has d100 granularity`,
          ...(candidate.provenance[0]?.location === undefined
            ? {}
            : { location: candidate.provenance[0].location }),
          details: { scenarioId: scenario.id, candidateId: candidate.id },
        });
      const finalTrace = candidate.trace.at(-1);
      if (candidate.unresolved.some(({ code }) => code === 'VALUE_NON_FINITE'))
        diagnostics.push({
          code: 'PROBABILITY_NON_FINITE_VALUE',
          severity: 'error',
          category: 'validation',
          message: `${candidate.id} produces a non-finite value in ${scenario.id}; the result is withheld`,
          ...(candidate.provenance[0]?.location === undefined
            ? {}
            : { location: candidate.provenance[0].location }),
          details: { scenarioId: scenario.id, candidateId: candidate.id },
        });
      if ((finalTrace?.after?.value ?? 0) < 0)
        diagnostics.push({
          code: 'PROBABILITY_NEGATIVE_VALUE_CLAMPED',
          severity: 'warning',
          category: 'validation',
          message: `${candidate.id} evaluates below zero in ${scenario.id} and is clamped before selection`,
          ...(candidate.provenance[0]?.location === undefined
            ? {}
            : { location: candidate.provenance[0].location }),
          details: {
            scenarioId: scenario.id,
            candidateId: candidate.id,
            value: finalTrace!.after!.value,
          },
        });
      for (const step of candidate.trace) {
        const before = Math.abs(step.before?.value ?? 0);
        const after = Math.abs(step.after?.value ?? 0);
        if (before > 0 && after / before >= thresholds.extremeGrowthRatio)
          diagnostics.push({
            code: 'PROBABILITY_EXTREME_MODIFIER_GROWTH',
            severity: 'warning',
            category: 'design',
            message: `${candidate.id} exceeds the configured modifier-growth ratio in one step`,
            ...(step.provenance?.location === undefined
              ? {}
              : { location: step.provenance.location }),
            details: { scenarioId: scenario.id, candidateId: candidate.id, before, after },
          });
      }
      if (
        candidate.conditionalProbabilityInterval !== undefined &&
        candidate.conditionalProbabilityInterval.high -
          candidate.conditionalProbabilityInterval.low >=
          0.5
      )
        diagnostics.push({
          code: 'PROBABILITY_UNKNOWN_INPUT_DOMINATES_RESULT',
          severity: 'warning',
          category: 'validation',
          message: `Uncertain inputs span at least 50 percentage points for ${candidate.id} in ${scenario.id}`,
          details: {
            scenarioId: scenario.id,
            candidateId: candidate.id,
            interval: candidate.conditionalProbabilityInterval,
          },
        });
      if (
        candidate.cumulativeChance !== undefined &&
        candidate.cumulativeChance < thresholds.negligibleCumulativeChance &&
        (scenario.horizonDays ?? 0) > 0
      )
        diagnostics.push({
          code: 'MTTH_HORIZON_CHANCE_NEGLIGIBLE',
          severity: 'info',
          category: 'design',
          message: `${candidate.id} is below the configured cumulative-chance threshold inside the requested horizon`,
          details: {
            scenarioId: scenario.id,
            candidateId: candidate.id,
            horizonDays: scenario.horizonDays,
            cumulativeChance: candidate.cumulativeChance,
          },
        });
    }
    if (
      surface.adapter.selectionRule === 'proportional_categorical' &&
      scenario.poolComplete &&
      scenario.candidates.some(({ eligibility }) => eligibility === 'true') &&
      scenario.candidates
        .filter(({ eligibility }) => eligibility === 'true')
        .every(
          ({ rawValue }) =>
            typeof rawValue === 'object' && rawValue !== null && rawValue.value === 0,
        )
    )
      diagnostics.push({
        code: 'PROBABILITY_ALL_ELIGIBLE_VALUES_ZERO',
        severity: 'warning',
        category: 'validation',
        message: `All eligible values are zero in ${scenario.id}; adapter fallback behavior controls the result`,
        details: { scenarioId: scenario.id, adapterId: surface.adapter.id },
      });
  }
  for (const scenario of scenarios)
    if (scenario.timingIntervals?.some(({ eligibility }) => eligibility === 'unresolved') === true)
      diagnostics.push({
        code: 'MTTH_SCHEDULE_INTERVAL_UNRESOLVED',
        severity: 'warning',
        category: 'validation',
        message: `Scenario ${scenario.id} has a timing interval whose eligibility cannot be established`,
        details: {
          scenarioId: scenario.id,
          unresolvedIntervals: scenario.timingIntervals.filter(
            ({ eligibility }) => eligibility === 'unresolved',
          ),
        },
      });
  for (const candidate of surface.candidates) {
    const results = scenarios.flatMap((scenario) => {
      const result = scenario.candidates.find(({ id }) => id === candidate.id);
      return result === undefined ? [] : [{ scenario, result }];
    });
    if (results.length > 0 && results.every(({ result }) => result.eligibility === 'false'))
      diagnostics.push({
        code: 'PROBABILITY_OUTCOME_NEVER_ELIGIBLE',
        severity: 'warning',
        category: 'design',
        message: `${candidate.id} is never eligible across the supplied scenarios`,
        ...(candidate.provenance[0]?.location === undefined
          ? {}
          : { location: candidate.provenance[0].location }),
        details: { candidateId: candidate.id, scenarios: results.length },
      });
    const modifierKeys = new Set(
      results.flatMap(({ result }) =>
        result.trace
          .filter(({ operation }) => operation !== 'eligibility')
          .map(({ operation, expression }) => `${operation}:${expression}`),
      ),
    );
    for (const key of modifierKeys) {
      const applications = results.flatMap(({ result }) =>
        result.trace.filter(({ operation, expression }) => `${operation}:${expression}` === key),
      );
      if (applications.length > 0 && applications.every(({ applied }) => applied === 'false'))
        diagnostics.push({
          code: 'PROBABILITY_MODIFIER_UNSATISFIED_IN_SCENARIOS',
          severity: 'info',
          category: 'design',
          message: `${candidate.id} modifier ${key} is not active in any supplied scenario`,
          ...(applications[0]?.provenance?.location === undefined
            ? {}
            : { location: applications[0].provenance.location }),
          details: { candidateId: candidate.id, modifier: key, scenarios: results.length },
        });
    }
    const sourceTerms = [
      ...new Map(
        results
          .flatMap(({ result }) => result.trace)
          .filter(
            ({ operation, conditionExpression }) =>
              operation !== 'eligibility' && conditionExpression !== undefined,
          )
          .map((step) => [
            hashCanonical({
              path: step.provenance?.path,
              astPath: step.provenance?.astPath,
              location: step.provenance?.location,
              operation: step.operation,
              expression: step.expression,
              conditionExpression: step.conditionExpression,
            }),
            step,
          ]),
      ).values(),
    ];
    const exactModifierGroups = new Map<string, typeof sourceTerms>();
    const conditionGroups = new Map<string, typeof sourceTerms>();
    for (const term of sourceTerms) {
      const exactKey = `${term.operation}\0${term.expression}\0${term.conditionExpression ?? ''}`;
      exactModifierGroups.set(exactKey, [...(exactModifierGroups.get(exactKey) ?? []), term]);
      const conditionKey = `${term.operation}\0${term.conditionExpression ?? ''}`;
      conditionGroups.set(conditionKey, [...(conditionGroups.get(conditionKey) ?? []), term]);
    }
    for (const [signature, terms] of exactModifierGroups) {
      if (terms.length < 2) continue;
      diagnostics.push({
        code: 'PROBABILITY_DUPLICATE_MODIFIER',
        severity: 'warning',
        category: 'design',
        message: `${candidate.id} repeats the same modifier operation and condition`,
        ...(terms[0]?.provenance?.location === undefined
          ? {}
          : { location: terms[0].provenance.location }),
        details: { candidateId: candidate.id, signature, occurrences: terms.length },
      });
    }
    for (const [condition, terms] of conditionGroups) {
      if (new Set(terms.map(({ expression }) => expression)).size < 2) continue;
      diagnostics.push({
        code: 'PROBABILITY_CONFLICTING_MODIFIER_CONDITION',
        severity: 'warning',
        category: 'design',
        message: `${candidate.id} applies different modifier values under the same condition`,
        ...(terms[0]?.provenance?.location === undefined
          ? {}
          : { location: terms[0].provenance.location }),
        details: {
          candidateId: candidate.id,
          condition,
          expressions: [...new Set(terms.map(({ expression }) => expression))],
        },
      });
    }
  }
  const dominantCounts = new Map<string, number>();
  for (const scenario of scenarios) {
    const dominant = scenario.candidates.find(
      ({ conditionalProbability }) =>
        conditionalProbability !== undefined &&
        conditionalProbability !== null &&
        conditionalProbability >= thresholds.dominantProbability,
    );
    if (dominant !== undefined)
      dominantCounts.set(dominant.id, (dominantCounts.get(dominant.id) ?? 0) + 1);
  }
  for (const [candidateId, count] of dominantCounts) {
    if (scenarios.length >= 2 && count / scenarios.length >= thresholds.dominantScenarioPrevalence)
      diagnostics.push({
        code: 'PROBABILITY_OUTCOME_DOMINANT_ACROSS_SCENARIOS',
        severity: 'warning',
        category: 'design',
        message: `${candidateId} exceeds the configured dominance threshold in ${count} of ${scenarios.length} supplied scenarios`,
        details: { candidateId, dominantScenarios: count, suppliedScenarios: scenarios.length },
      });
  }
  const orderedSweep = [...(extra.sweep?.points ?? [])].sort(
    (left, right) =>
      left.scenarioId.localeCompare(right.scenarioId) ||
      left.path.localeCompare(right.path) ||
      left.value - right.value,
  );
  for (let index = 1; index < orderedSweep.length; index += 1) {
    const before = orderedSweep[index - 1]!;
    const after = orderedSweep[index]!;
    if (before.scenarioId !== after.scenarioId || before.path !== after.path) continue;
    for (const candidate of after.candidates) {
      const previous = before.candidates.find(({ id }) => id === candidate.id);
      const beforeValue = previous?.conditionalProbability ?? previous?.rawValue;
      const afterValue = candidate.conditionalProbability ?? candidate.rawValue;
      if (
        beforeValue !== undefined &&
        afterValue !== undefined &&
        Math.abs(afterValue - beforeValue) >= thresholds.thresholdCliffDelta
      )
        diagnostics.push({
          code: 'PROBABILITY_SWEEP_THRESHOLD_CLIFF',
          severity: 'warning',
          category: 'design',
          message: `${candidate.id} exceeds the configured change threshold between adjacent sweep points`,
          details: {
            scenarioId: after.scenarioId,
            candidateId: candidate.id,
            path: after.path,
            between: [before.value, after.value],
            delta: afterValue - beforeValue,
          },
        });
    }
  }
  for (const band of extra.acceptanceBands ?? []) {
    const matchingScenarios = scenarios.filter(
      ({ id }) => band.scenarioId === undefined || band.scenarioId === id,
    );
    if (matchingScenarios.length === 0)
      diagnostics.push({
        code: 'PROBABILITY_ACCEPTANCE_BAND_UNRESOLVED',
        severity: 'warning',
        category: 'validation',
        message: `Acceptance band ${band.id} names no supplied scenario`,
        details: { band },
      });
    for (const scenario of matchingScenarios) {
      const candidate = scenario.candidates.find(({ id }) => id === band.candidateId);
      const value = candidateMetric(candidate, band.metric);
      if (value === undefined) {
        diagnostics.push({
          code: 'PROBABILITY_ACCEPTANCE_BAND_UNRESOLVED',
          severity: 'warning',
          category: 'validation',
          message: `Acceptance band ${band.id} cannot be evaluated for ${scenario.id}`,
          details: { band, scenarioId: scenario.id },
        });
        if (band.min !== undefined && band.min > 0)
          diagnostics.push({
            code: 'PROBABILITY_INTENDED_OUTCOME_UNREACHABLE',
            severity: 'warning',
            category: 'design',
            message: `${band.candidateId} cannot be shown to reach the intended minimum in ${scenario.id}`,
            details: { band, scenarioId: scenario.id },
          });
        continue;
      }
      if (insideBand(value, band)) continue;
      diagnostics.push({
        code: 'PROBABILITY_ACCEPTANCE_BAND_MISSED',
        severity: 'warning',
        category: 'design',
        message: `${band.candidateId} is outside acceptance band ${band.id} in ${scenario.id}`,
        ...(candidate?.provenance[0]?.location === undefined
          ? {}
          : { location: candidate.provenance[0].location }),
        details: { band, scenarioId: scenario.id, value },
      });
      if (
        band.max !== undefined &&
        value > band.max &&
        (band.metric === 'conditional_probability' || band.metric === 'cumulative_chance')
      )
        diagnostics.push({
          code: 'PROBABILITY_RARE_OUTCOME_UNEXPECTEDLY_COMMON',
          severity: 'warning',
          category: 'design',
          message: `${band.candidateId} exceeds its declared maximum in ${scenario.id}`,
          details: { band, scenarioId: scenario.id, value },
        });
      if (
        band.min !== undefined &&
        value < band.min &&
        (candidate?.eligibility === 'false' || value <= thresholds.starvedProbability)
      )
        diagnostics.push({
          code: 'PROBABILITY_INTENDED_OUTCOME_UNREACHABLE',
          severity: 'warning',
          category: 'design',
          message: `${band.candidateId} is effectively unreachable relative to acceptance band ${band.id}`,
          details: { band, scenarioId: scenario.id, value },
        });
    }
    if (
      extra.sweep !== undefined &&
      (band.metric === 'raw_value' || band.metric === 'conditional_probability')
    ) {
      const values = extra.sweep.points.flatMap((point) => {
        if (band.scenarioId !== undefined && point.scenarioId !== band.scenarioId) return [];
        const candidate = point.candidates.find(({ id }) => id === band.candidateId);
        const value =
          band.metric === 'raw_value' ? candidate?.rawValue : candidate?.conditionalProbability;
        return value === undefined ? [] : [value];
      });
      if (values.length === 0 || !values.some((value) => insideBand(value, band)))
        diagnostics.push({
          code: 'PROBABILITY_SWEEP_TARGET_BAND_UNREACHED',
          severity: 'warning',
          category: 'design',
          message: `The tested sweep never reaches acceptance band ${band.id}`,
          details: { band, testedValues: values.length },
        });
    }
  }
  for (const issue of extra.unresolved ?? []) {
    if (
      issue.code !== 'CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY' &&
      issue.code !== 'MONTE_CARLO_RARE_OUTCOME_UNRESOLVED'
    )
      continue;
    diagnostics.push({
      code: issue.code,
      severity: 'warning',
      category: 'validation',
      message: issue.message,
      ...(issue.provenance?.location === undefined ? {} : { location: issue.provenance.location }),
      ...(issue.details === undefined ? {} : { details: issue.details }),
    });
  }
  return diagnostics;
}

/** Reports an installed game the adapters were not checked against (#70). */
export function gameVersionDiagnostics(verification: GameVersionVerification): Diagnostic[] {
  if (verification.status !== 'workspace_observed') return [];
  return [
    {
      code: 'PROBABILITY_GAME_BUILD_UNVERIFIED',
      severity: 'warning',
      category: 'configuration',
      message: `The installed game is ${verification.observedVersion ?? verification.observedRawVersion ?? 'unknown'}, but the weighting rules were checked against ${verification.adapterTarget}. The documented rules are applied unchanged, so recheck results that depend on rules the new build may have changed.`,
      details: {
        adapterTarget: verification.adapterTarget,
        ...(verification.observedRawVersion === undefined
          ? {}
          : { observedRawVersion: verification.observedRawVersion }),
        ...(verification.observedChecksum === undefined
          ? {}
          : { observedChecksum: verification.observedChecksum }),
      },
    },
  ];
}

function deduplicateUnresolved(values: readonly ProbabilityUnresolved[]): ProbabilityUnresolved[] {
  const output = new Map<string, ProbabilityUnresolved>();
  for (const value of values) {
    const key = hashCanonical({
      code: value.code,
      message: value.message,
      path: value.path,
      candidateId: value.candidateId,
      provenance: value.provenance,
    });
    if (!output.has(key)) output.set(key, value);
  }
  return [...output.values()];
}

function resultStatus(
  unresolved: readonly ProbabilityUnresolved[],
): ProbabilityAnalysisResult['status'] {
  return unresolved.length === 0 ? 'complete' : 'partial';
}

function resultWithoutResources(result: ProbabilityAnalysisResult): ProbabilityAnalysisResult {
  return { ...result, resources: [] };
}

function visualOutputs(outputs: readonly string[] | undefined): ProbabilityVisual[] {
  return (outputs ?? []).filter((output): output is ProbabilityVisual => output !== 'json');
}

function customSurface(
  manifest: CustomWeightedPoolManifest,
  sourceRevision: string,
): WeightedSurface {
  const sourceHash = hashCanonical(manifest);
  return {
    id: manifest.id,
    adapter: probabilityAdapter('custom_weighted_pool'),
    candidates: manifest.candidates.map((candidate) => ({
      id: candidate.id,
      adapterId: 'custom_weighted_pool',
      sourceKind: 'custom_pool_candidate',
      defaultValue: String(candidate.weight),
      valueExpression: String(candidate.weight),
      provenance: [
        {
          path: `manifest:${manifest.id}`,
          rootKind: 'fixture',
          loadOrder: 0,
          sourceHash,
          symbol: candidate.id,
        },
      ],
      metadata: {
        ...(candidate.category === undefined ? {} : { category: candidate.category }),
        oneTime: candidate.oneTime ?? false,
      },
    })),
    poolComplete: true,
    sourceRevision,
    sourceHash,
    filesScanned: [],
    unsupported: [],
  };
}

function customPoolScenarios(
  surface: WeightedSurface,
  manifest: CustomWeightedPoolManifest,
  scenarioSet: ProbabilityScenarioSet,
): ProbabilityAnalysisResult['scenarios'] {
  return scenarioSet.scenarios.map((scenario) => {
    const point = evaluateCustomPoolPoint(manifest, scenario);
    const ordered = [...point.candidates].sort(
      (left, right) => right.probability - left.probability || compareCodeUnits(left.id, right.id),
    );
    const rank = new Map(ordered.map((candidate, index) => [candidate.id, index + 1]));
    const candidates = point.candidates.map((candidate) => {
      const exactWeight = Rational.parse(candidate.weight);
      const exactPoolTotal = Rational.parse(point.poolTotal);
      const exactProbability = !candidate.eligible
        ? Rational.zero
        : manifest.selection.mode === 'categorical_weighted'
          ? exactWeight !== undefined && exactPoolTotal !== undefined && !exactPoolTotal.isZero()
            ? exactWeight.divide(exactPoolTotal)
            : undefined
          : exactWeight?.divide(new Rational(100n)).max(Rational.zero).min(Rational.one);
      const unresolved = point.unresolved.filter(
        ({ candidateId }) => candidateId === undefined || candidateId === candidate.id,
      );
      return {
        id: candidate.id,
        eligibility: candidate.eligible ? ('true' as const) : ('false' as const),
        supportLevel: unresolved.length === 0 ? ('exact' as const) : ('unsupported' as const),
        rawValue: exactWeight?.toJSON() ?? null,
        conditionalProbability: candidate.probability,
        ...(exactProbability === undefined
          ? {}
          : { exactConditionalProbability: exactProbability.toJSON() }),
        rank: candidate.eligible ? (rank.get(candidate.id) ?? null) : null,
        trace: [],
        provenance: surface.candidates.find(({ id }) => id === candidate.id)?.provenance ?? [],
        unresolved,
      };
    });
    const eligible = ordered.filter(({ eligible }) => eligible);
    return {
      id: scenario.id,
      ...(scenario.label === undefined ? {} : { label: scenario.label }),
      ...(scenario.prevalence === undefined ? {} : { prevalence: scenario.prevalence }),
      poolComplete: true,
      supportLevel: point.unresolved.length === 0 ? ('exact' as const) : ('unsupported' as const),
      candidates,
      ...(Rational.parse(point.poolTotal) === undefined
        ? {}
        : { poolTotal: Rational.parse(point.poolTotal)!.toJSON() }),
      summary: {
        topOutcomes: eligible.slice(0, 3).map(({ id }) => id),
        bottomEligibleOutcomes: eligible.slice(-3).map(({ id }) => id),
        impossibleOutcomes: ordered
          .filter(({ probability }) => probability === 0)
          .map(({ id }) => id),
        unresolvedOutcomes: candidates
          .filter(({ unresolved }) => unresolved.length > 0)
          .map(({ id }) => id),
        dominantFactors: [],
      },
      unresolved: point.unresolved,
    };
  });
}

export class ProbabilityAnalyzer {
  private readonly state: AnalyzerState;

  public constructor(private readonly engine: CoreEngine) {
    this.state = analyzerState(engine);
  }

  /** Release source snapshots and analysis results after an idle MCP batch. */
  public clearCaches(): void {
    this.state.byId.clear();
    this.state.byCacheKey.clear();
    this.engine.releaseScanCaches();
  }

  private async retainedAnalysis(
    request: ProbabilityRenderRequest,
  ): Promise<ProbabilityAnalysisResult> {
    const workspace = this.engine.resolver.get(request.workspaceId, request.principal);
    const candidates = (await this.engine.artifacts.list(workspace, request.signal)).filter(
      ({ name }) => name === `${request.analysisId}.json`,
    );
    for (const artifact of candidates) {
      request.signal?.throwIfAborted();
      try {
        const logical = await this.engine.artifacts.readLogical(
          workspace,
          artifact.uri,
          { mimeType: 'application/json', maxBytes: 134_217_728, maxChunks: 2_048 },
          request.signal,
        );
        const result = probabilityAnalysisResultSchema.parse(
          JSON.parse(logical.bytes.toString('utf8')) as unknown,
        ) as unknown as ProbabilityAnalysisResult;
        if (
          result.analysisId !== request.analysisId ||
          result.metadata.workspaceId !== request.workspaceId ||
          result.operation === 'render'
        )
          continue;
        rememberAnalysis(this.state, result);
        return result;
      } catch (error) {
        if (error instanceof ServiceError && error.code === 'ARTIFACT_WORKSPACE_MISMATCH')
          throw error;
      }
    }
    throw new ServiceError(
      'PROBABILITY_ANALYSIS_NOT_CACHED',
      'Render requires a retained analysis ID from this authorized workspace',
      { analysisId: request.analysisId },
    );
  }

  private async scan(
    context: ProbabilityServiceContext,
    sourcePaths: readonly (string | undefined)[] = [],
    emptyScope: 'domain' | 'shared' | 'none' = 'domain',
  ): Promise<ScanSnapshot> {
    if (context.refresh === true) this.engine.invalidate(context.workspaceId);
    const workspace = this.engine.resolver.get(context.workspaceId, context.principal);
    const selectedSourcePaths = sourcePaths.filter(
      (sourcePath): sourcePath is string => sourcePath !== undefined,
    );
    return this.engine.scan(
      context.workspaceId,
      {
        patterns:
          selectedSourcePaths.length > 0
            ? probabilityDomainScanPatterns(workspace, selectedSourcePaths)
            : emptyScope === 'domain'
              ? probabilityDomainScanPatterns(workspace)
              : emptyScope === 'shared'
                ? probabilitySharedDefinitionPatterns()
                : [],
      },
      context.principal,
      context.signal,
    );
  }

  private async verifyGameVersion(
    context: ProbabilityServiceContext,
    adapter: ProbabilityAdapterId,
  ): Promise<GameVersionVerification> {
    const workspace = this.engine.resolver.get(context.workspaceId, context.principal);
    if (adapter === 'custom_weighted_pool' || workspace.gameRoot === undefined)
      return { status: 'adapter_target_only', adapterTarget: VERIFIED_GAME_VERSION };
    const sourcePath = path.join(workspace.gameRoot, 'launcher-settings.json');
    const unknown = (reason: string): GameVersionVerification => ({
      status: 'version_unknown',
      adapterTarget: VERIFIED_GAME_VERSION,
      sourcePath,
      reason,
    });
    let parsed: unknown;
    try {
      parsed = JSON.parse(await readFile(sourcePath, 'utf8')) as unknown;
    } catch (error) {
      return unknown(error instanceof Error ? error.message : String(error));
    }
    if (typeof parsed !== 'object' || parsed === null)
      return unknown('launcher-settings.json does not contain a version object');
    const settings = parsed as Record<string, unknown>;
    const observedVersion = typeof settings.version === 'string' ? settings.version : undefined;
    const observedRawVersion =
      typeof settings.rawVersion === 'string' ? settings.rawVersion : undefined;
    const observedChecksum = observedVersion?.match(/\(([a-z0-9]+)\)\s*$/iu)?.[1]?.toLowerCase();
    if (observedVersion === undefined || observedRawVersion === undefined)
      return unknown('launcher-settings.json is missing version or rawVersion');
    // Any installed version is analyzed with the documented rules; the observed identity is
    // recorded so a result can be traced to the game it describes.
    return {
      status:
        observedRawVersion === VERIFIED_GAME_RAW_VERSION &&
        observedChecksum === VERIFIED_GAME_CHECKSUM
          ? 'workspace_verified'
          : 'workspace_observed',
      adapterTarget: VERIFIED_GAME_VERSION,
      sourcePath,
      observedVersion,
      observedRawVersion,
      ...(observedChecksum === undefined ? {} : { observedChecksum }),
    };
  }

  private metadata(
    context: ProbabilityServiceContext,
    snapshot: ScanSnapshot,
    surface: WeightedSurface,
    scenarioSet: ProbabilityScenarioSet,
    candidatePool: readonly string[],
    gameVersionVerification: GameVersionVerification,
    extra: Record<string, unknown> = {},
  ): ProbabilityAnalysisResult['metadata'] {
    const workspace = this.engine.resolver.get(context.workspaceId, context.principal);
    const scenarioHash = hashCanonical(scenarioSet);
    const candidatePoolHash = hashCanonical(candidatePool);
    const cacheKey = hashCanonical({
      workspaceIdentity: workspace.workspaceIdentity,
      sourceRevision: snapshot.revision,
      sourceHash: surface.sourceHash,
      scenarioHash,
      candidatePoolHash,
      adapter: surface.adapter,
      gameVersionVerification,
      extra,
    });
    return {
      workspaceId: context.workspaceId,
      workspaceIdentity: workspace.workspaceIdentity,
      ...(typeof extra.sourceScope === 'string'
        ? {
            sourceScope: extra.sourceScope as NonNullable<
              ProbabilityAnalysisResult['metadata']['sourceScope']
            >,
          }
        : {}),
      ...(Array.isArray(extra.sourcePaths) && extra.sourcePaths.length > 0
        ? { sourcePaths: extra.sourcePaths as string[] }
        : {}),
      sourceRevision: snapshot.revision,
      sourceHash: surface.sourceHash,
      scenarioHash,
      candidatePoolHash,
      gameVersion: surface.adapter.gameVersion,
      gameVersionVerification,
      adapterId: surface.adapter.id,
      adapterVersion: surface.adapter.version,
      ...(Array.isArray(extra.requestedMetrics)
        ? { requestedMetrics: extra.requestedMetrics as ProbabilityMetric[] }
        : {}),
      ...(typeof extra.seed === 'number' ? { seed: extra.seed } : {}),
      ...(typeof extra.samples === 'number' ? { samples: extra.samples } : {}),
      numericalPrecision:
        'exact bigint rationals for finite source arithmetic; IEEE-754 for hazards, distributions, and sampled summaries',
      cacheKey,
    };
  }

  private buildResult(
    operation: ProbabilityAnalysisResult['operation'],
    metadata: ProbabilityAnalysisResult['metadata'],
    surface: WeightedSurface,
    scenarios: ProbabilityAnalysisResult['scenarios'],
    extra: {
      sweep?: NonNullable<ProbabilityAnalysisResult['sweep']>;
      simulation?: SimulationSummary[];
      sequence?: SequenceSummary;
      comparison?: ComparisonSummary;
      unresolved?: ProbabilityUnresolved[];
      acceptanceBands?: ProbabilityAcceptanceBand[];
      diagnosticThresholds?: ProbabilityDiagnosticThresholds;
      diagnostics?: Diagnostic[];
    } = {},
  ): ProbabilityAnalysisResult {
    const unresolved = deduplicateUnresolved([
      ...surface.unsupported,
      ...scenarios.flatMap(({ unresolved: items }) => items),
      ...(extra.unresolved ?? []),
    ]);
    const analysisId = `probability-${metadata.cacheKey.slice(0, 24)}`;
    const prevalenceRows = scenarios.filter(
      (scenario): scenario is typeof scenario & { prevalence: number } =>
        scenario.prevalence !== undefined,
    );
    const prevalenceTotal = prevalenceRows.reduce((sum, scenario) => sum + scenario.prevalence, 0);
    const aggregateCandidateIds = [
      ...new Set(prevalenceRows.flatMap(({ candidates }) => candidates.map(({ id }) => id))),
    ].sort();
    const prevalenceAggregate =
      prevalenceTotal <= 0
        ? undefined
        : {
            prevalenceTotal,
            candidates: aggregateCandidateIds.map((id) => {
              const rows = prevalenceRows.flatMap((scenario) => {
                const candidate = scenario.candidates.find((item) => item.id === id);
                return candidate === undefined ? [] : [{ scenario, candidate }];
              });
              const probabilityRows = rows.filter(
                ({ candidate }) =>
                  candidate.conditionalProbability !== undefined &&
                  candidate.conditionalProbability !== null,
              );
              return {
                id,
                eligibilityPrevalence:
                  rows.reduce(
                    (sum, { scenario, candidate }) =>
                      sum + (candidate.eligibility === 'true' ? scenario.prevalence : 0),
                    0,
                  ) / prevalenceTotal,
                ...(probabilityRows.length === rows.length
                  ? {
                      weightedConditionalProbability:
                        probabilityRows.reduce(
                          (sum, { scenario, candidate }) =>
                            sum + scenario.prevalence * candidate.conditionalProbability!,
                          0,
                        ) / prevalenceTotal,
                    }
                  : {}),
              };
            }),
          };
    return {
      schemaVersion: '1.0',
      status: resultStatus(unresolved),
      operation,
      analysisId,
      metadata,
      adapter: surface.adapter,
      scenarios,
      ...(prevalenceAggregate === undefined ? {} : { prevalenceAggregate }),
      diagnostics: [
        ...diagnosticsFor(scenarios, surface, {
          ...(metadata.requestedMetrics === undefined
            ? {}
            : { requestedMetrics: metadata.requestedMetrics }),
          ...(extra.sweep === undefined ? {} : { sweep: extra.sweep }),
          ...(extra.simulation === undefined ? {} : { simulation: extra.simulation }),
          ...(extra.acceptanceBands === undefined
            ? {}
            : { acceptanceBands: extra.acceptanceBands }),
          ...(extra.diagnosticThresholds === undefined
            ? {}
            : { diagnosticThresholds: extra.diagnosticThresholds }),
          ...(extra.unresolved === undefined ? {} : { unresolved: extra.unresolved }),
        }),
        ...gameVersionDiagnostics(metadata.gameVersionVerification),
        ...(extra.diagnostics ?? []),
      ],
      unresolved,
      ...(extra.sweep === undefined ? {} : { sweep: extra.sweep }),
      ...(extra.simulation === undefined ? {} : { simulation: extra.simulation }),
      ...(extra.sequence === undefined ? {} : { sequence: extra.sequence }),
      ...(extra.comparison === undefined ? {} : { comparison: extra.comparison }),
      resources: [],
    };
  }

  private async store(
    result: ProbabilityAnalysisResult,
    outputs: readonly string[] | undefined,
    includeHtml = false,
    signal?: AbortSignal,
    principal?: string,
  ): Promise<ProbabilityAnalysisResult> {
    const cached = this.state.byCacheKey.get(result.metadata.cacheKey);
    const workspace = this.engine.resolver.get(result.metadata.workspaceId, principal);
    if (
      cached?.operation === result.operation &&
      cached.status === result.status &&
      visualOutputs(outputs).length === 0 &&
      (await this.engine.artifacts.available(workspace, cached.resources, signal))
    )
      return cached;
    const provenance = {
      kind: 'probability-analysis',
      toolVersion: PACKAGE_VERSION,
      schemaVersion: 'probability-analysis.v1',
      sourceHashes: { aggregate: result.metadata.sourceHash },
      metadata: {
        analysisId: result.analysisId,
        operation: result.operation,
        adapterId: result.adapter.id,
        adapterVersion: result.adapter.version,
        scenarioHash: result.metadata.scenarioHash,
        candidatePoolHash: result.metadata.candidatePoolHash,
      },
    };
    const visuals = visualOutputs(outputs);
    const rendered = await renderProbabilityResult(
      result,
      visuals,
      includeHtml,
      provenance,
      signal,
    );
    const writes = [
      {
        name: `${result.analysisId}.json`,
        mimeType: 'application/json',
        content: `${canonicalJson(resultWithoutResources(result))}\n`,
        provenance,
        description: 'Authoritative AI and MTTH scenario analysis JSON',
      },
      ...rendered.writes,
    ];
    const stored = await this.engine.artifacts.withAtomicChunkedWrites(
      workspace,
      writes,
      (artifacts) => Promise.resolve([...artifacts]),
      signal,
    );
    const complete = { ...result, resources: stored.map(publicArtifactLink) };
    if (complete.operation !== 'render') {
      rememberAnalysis(this.state, complete);
    }
    return complete;
  }

  public async inspect(
    context: ProbabilityServiceContext,
    adapter?: ProbabilityAdapterId,
    source?: ProbabilitySourceInput,
    candidatePool: readonly string[] = [],
    customPoolManifest?: CustomWeightedPoolManifest,
  ): Promise<ProbabilityInspectResult> {
    if (source === undefined && customPoolManifest === undefined)
      return { adapters: probabilityAdapters(), artifacts: [], filesScanned: [] };
    if (customPoolManifest !== undefined && source !== undefined)
      throw new ServiceError(
        'PROBABILITY_INPUT_AMBIGUOUS',
        'Provide either source or customPoolManifest for inspection',
      );
    if (
      customPoolManifest !== undefined &&
      adapter !== undefined &&
      adapter !== 'custom_weighted_pool'
    )
      throw new ServiceError(
        'PROBABILITY_ADAPTER_MISMATCH',
        'customPoolManifest inspection requires adapter custom_weighted_pool',
      );
    const snapshot = await this.scan(
      context,
      [source?.path, source?.snapshotPath],
      source === undefined ? 'none' : source.inlineClausewitz === undefined ? 'domain' : 'shared',
    );
    if (customPoolManifest !== undefined) {
      const surface = customSurface(customPoolManifest, snapshot.revision);
      const gameVersionVerification = await this.verifyGameVersion(context, 'custom_weighted_pool');
      const report = {
        schemaVersion: 'probability-inspection.v2',
        workspaceId: context.workspaceId,
        surface: {
          id: surface.id,
          adapter: surface.adapter,
          poolComplete: true,
          sourceRevision: surface.sourceRevision,
          sourceHash: surface.sourceHash,
          gameVersionVerification,
          candidateCount: surface.candidates.length,
          candidates: surface.candidates.map((candidate) => ({
            id: candidate.id,
            sourceKind: candidate.sourceKind,
            provenance: candidate.provenance,
            hasEligibility:
              customPoolManifest.candidates.find(({ id }) => id === candidate.id)?.eligibleWhen !==
              undefined,
            hasWeightBlock: true,
            requiredInputs: [],
            referencedProvenance: [],
            analysisSupport: 'exact' as const,
          })),
          requiredInputs: [],
          unsupported: [],
        },
      };
      const workspace = this.engine.resolver.get(context.workspaceId, context.principal);
      const artifact = await this.engine.artifacts.putChunked(
        workspace,
        `probability-inspect-${surface.sourceHash.slice(0, 12)}.json`,
        'application/json',
        `${canonicalJson(report)}\n`,
        {
          kind: 'probability-inspection',
          toolVersion: PACKAGE_VERSION,
          schemaVersion: 'probability-inspection.v2',
          sourceHashes: { aggregate: surface.sourceHash },
        },
        'Declared custom weighted-pool inventory',
        context.signal,
      );
      return {
        adapters: probabilityAdapters(),
        surface: report.surface,
        artifacts: [publicArtifactLink(artifact)],
        filesScanned: [],
      };
    }
    const selectedSource = source!;
    const storeDiscovery = async (
      inventory: WeightedSurfaceInventory,
      reason: NonNullable<ProbabilityInspectResult['discovery']>['reason'],
    ): Promise<ProbabilityInspectResult> => {
      const availableAdapters = inventory.adapters.filter(
        ({ candidateCount }) => candidateCount > 0,
      );
      const matchingIdentifier = availableAdapters.filter(
        ({ identifierMatchCount }) =>
          selectedSource.identifier !== undefined && identifierMatchCount > 0,
      );
      const matchingPool = availableAdapters.filter(
        ({ candidatePoolMatchCount }) => candidatePool.length > 0 && candidatePoolMatchCount > 0,
      );
      const requested = availableAdapters.find(({ adapterId }) => adapterId === adapter);
      const ranked = [
        ...(matchingIdentifier.length > 0
          ? matchingIdentifier
          : matchingPool.length > 0
            ? matchingPool
            : requested === undefined
              ? availableAdapters
              : [requested]),
      ].sort(
        (left, right) =>
          right.identifierMatchCount - left.identifierMatchCount ||
          right.candidatePoolMatchCount - left.candidatePoolMatchCount ||
          right.candidateCount - left.candidateCount ||
          compareCodeUnits(left.adapterId, right.adapterId),
      );
      const suggested = ranked[0];
      const discovery: NonNullable<ProbabilityInspectResult['discovery']> = {
        ...(adapter === undefined ? {} : { requestedAdapter: adapter }),
        reason,
        sourceRevision: inventory.sourceRevision,
        sourceHash: inventory.sourceHash,
        availableAdapters,
        ...(suggested === undefined ? {} : { suggestedAdapter: suggested.adapterId }),
        exampleCandidateIds: suggested?.exampleCandidateIds ?? [],
      };
      const report = {
        schemaVersion: 'probability-inspection.v2',
        workspaceId: context.workspaceId,
        discovery,
      };
      const workspace = this.engine.resolver.get(context.workspaceId, context.principal);
      const artifact = await this.engine.artifacts.putChunked(
        workspace,
        `probability-inspect-${inventory.sourceHash.slice(0, 12)}.json`,
        'application/json',
        `${canonicalJson(report)}\n`,
        {
          kind: 'probability-inspection',
          toolVersion: PACKAGE_VERSION,
          schemaVersion: 'probability-inspection.v2',
          sourceHashes: { aggregate: inventory.sourceHash },
        },
        'Weighted-source adapter inventory and candidate examples',
        context.signal,
      );
      return {
        adapters: probabilityAdapters(),
        discovery,
        artifacts: [publicArtifactLink(artifact)],
        filesScanned: inventory.filesScanned,
      };
    };
    if (adapter === undefined) {
      const inventory = inventoryWeightedSurfaces(snapshot, selectedSource, candidatePool);
      return storeDiscovery(
        inventory,
        inventory.adapters.some(({ candidateCount }) => candidateCount > 0)
          ? 'source_inventory'
          : 'no_weighted_surfaces',
      );
    }
    const gameVersionVerification = await this.verifyGameVersion(context, adapter);
    let surface: WeightedSurface;
    try {
      surface = discoverWeightedSurface(snapshot, adapter, selectedSource, candidatePool);
    } catch (error) {
      if (
        !(error instanceof ServiceError) ||
        (error.code !== 'PROBABILITY_SURFACE_EMPTY' &&
          error.code !== 'PROBABILITY_IDENTIFIER_NOT_FOUND')
      )
        throw error;
      const inventory = inventoryWeightedSurfaces(snapshot, selectedSource, candidatePool);
      const requested = inventory.adapters.find(({ adapterId }) => adapterId === adapter);
      const reason =
        error.code === 'PROBABILITY_IDENTIFIER_NOT_FOUND'
          ? 'identifier_not_found'
          : requested !== undefined &&
              requested.candidateCount > 0 &&
              candidatePool.length > 0 &&
              requested.candidatePoolMatchCount === 0
            ? 'candidate_pool_not_found'
            : inventory.adapters.every(({ candidateCount }) => candidateCount === 0)
              ? 'no_weighted_surfaces'
              : 'requested_adapter_empty';
      return storeDiscovery(inventory, reason);
    }
    const definitions = ClausewitzEvaluationDefinitions.build(snapshot);
    const inspectedCandidates = evaluateExactCandidates(
      surface,
      { id: 'inspection', state: {} },
      definitions,
    );
    const requiredInputs = missingScenarioInputs(
      inspectedCandidates.flatMap(blockingInspectionUnresolved),
    );
    const report = {
      schemaVersion: 'probability-inspection.v2',
      workspaceId: context.workspaceId,
      surface: {
        id: surface.id,
        adapter: surface.adapter,
        poolComplete: surface.poolComplete,
        sourceRevision: surface.sourceRevision,
        sourceHash: surface.sourceHash,
        gameVersionVerification,
        candidateCount: surface.candidates.length,
        candidates: surface.candidates.map((candidate, index) => {
          const evaluated = inspectedCandidates[index]!;
          const blockingUnresolved = blockingInspectionUnresolved(evaluated);
          const candidateRequiredInputs = missingScenarioInputs(blockingUnresolved);
          return {
            id: candidate.id,
            sourceKind: candidate.sourceKind,
            provenance: candidate.provenance,
            hasEligibility: candidate.eligibilityBlock !== undefined,
            hasWeightBlock:
              candidate.weightBlock !== undefined || candidate.valueExpression !== undefined,
            requiredInputs: candidateRequiredInputs,
            referencedProvenance: evaluated.provenance.filter(
              ({ path, symbol }) =>
                !candidate.provenance.some(
                  (source) => source.path === path && source.symbol === symbol,
                ),
            ),
            analysisSupport:
              candidateRequiredInputs.length > 0
                ? ('requires_scenario' as const)
                : blockingUnresolved.length > 0
                  ? ('unresolved_source' as const)
                  : surface.adapter.selectionRule === 'score_only'
                    ? ('score_only' as const)
                    : surface.adapter.completePoolRequired && !surface.poolComplete
                      ? ('requires_complete_pool' as const)
                      : ('exact' as const),
          };
        }),
        requiredInputs,
        unsupported: surface.unsupported,
      },
    };
    const workspace = this.engine.resolver.get(context.workspaceId, context.principal);
    const artifact = await this.engine.artifacts.putChunked(
      workspace,
      `probability-inspect-${surface.sourceHash.slice(0, 12)}.json`,
      'application/json',
      `${canonicalJson(report)}\n`,
      {
        kind: 'probability-inspection',
        toolVersion: PACKAGE_VERSION,
        schemaVersion: 'probability-inspection.v2',
        sourceHashes: { aggregate: surface.sourceHash },
      },
      'Discovered weighted surfaces and adapter capabilities',
      context.signal,
    );
    return {
      adapters: probabilityAdapters(),
      surface: report.surface,
      artifacts: [publicArtifactLink(artifact)],
      filesScanned: surface.filesScanned,
    };
  }

  private async analyzeUnstored(
    operation: 'evaluate' | 'sweep' | 'simulate',
    request: ProbabilityAnalysisRequest,
    extra: Record<string, unknown> = {},
  ): Promise<{
    result: ProbabilityAnalysisResult;
    surface: WeightedSurface;
    definitions: ClausewitzEvaluationDefinitions;
    snapshot: ScanSnapshot;
  }> {
    request.signal?.throwIfAborted();
    if (
      request.scenarioSet.workspaceId !== undefined &&
      request.scenarioSet.workspaceId !== request.workspaceId
    )
      throw new ServiceError(
        'PROBABILITY_SCENARIO_WORKSPACE_MISMATCH',
        'Scenario set belongs to a different workspace',
      );
    const usingManifest = request.customPoolManifest !== undefined;
    if (usingManifest !== (request.source === undefined))
      throw new ServiceError(
        'PROBABILITY_INPUT_AMBIGUOUS',
        'Provide exactly one source or customPoolManifest',
      );
    if (
      usingManifest &&
      request.adapter !== undefined &&
      request.adapter !== 'custom_weighted_pool'
    )
      throw new ServiceError(
        'PROBABILITY_ADAPTER_MISMATCH',
        'customPoolManifest requires the custom_weighted_pool adapter',
      );
    const snapshot = await this.scan(
      request,
      [request.source?.path, request.source?.snapshotPath],
      usingManifest ? 'none' : request.source?.inlineClausewitz === undefined ? 'domain' : 'shared',
    );
    const resolvedAdapter = usingManifest
      ? 'custom_weighted_pool'
      : resolveSourceBackedAdapter(
          snapshot,
          request.source!,
          request.candidatePool ?? [],
          request.adapter,
        );
    const gameVersionVerification = await this.verifyGameVersion(request, resolvedAdapter);
    const surface = usingManifest
      ? customSurface(request.customPoolManifest!, snapshot.revision)
      : discoverWeightedSurface(
          snapshot,
          resolvedAdapter,
          request.source!,
          request.candidatePool ?? [],
        );
    const definitions = ClausewitzEvaluationDefinitions.build(snapshot);
    const metadata = this.metadata(
      request,
      snapshot,
      surface,
      request.scenarioSet,
      usingManifest
        ? request.customPoolManifest!.candidates.map(({ id }) => id)
        : (request.candidatePool ?? []),
      gameVersionVerification,
      {
        operation,
        sourceScope:
          request.source?.path !== undefined
            ? 'file'
            : request.source?.inlineClausewitz !== undefined
              ? 'shared'
              : request.source !== undefined
                ? 'domain'
                : 'none',
        sourcePaths: request.source?.path === undefined ? [] : [request.source.path],
        horizonDays: request.horizonDays,
        requestedMetrics: request.metrics,
        acceptanceBands: request.acceptanceBands,
        diagnosticThresholds: request.diagnosticThresholds,
        ...extra,
      },
    );
    const cached = this.state.byCacheKey.get(metadata.cacheKey);
    if (cached !== undefined) return { result: cached, surface, definitions, snapshot };
    const scenarios = usingManifest
      ? customPoolScenarios(surface, request.customPoolManifest!, request.scenarioSet)
      : evaluateSurfaceScenarios(
          surface,
          request.scenarioSet.scenarios,
          definitions,
          request.horizonDays,
        );
    return {
      result: this.buildResult(operation, metadata, surface, scenarios, {
        ...(request.acceptanceBands === undefined
          ? {}
          : { acceptanceBands: request.acceptanceBands }),
        ...(request.diagnosticThresholds === undefined
          ? {}
          : { diagnosticThresholds: request.diagnosticThresholds }),
      }),
      surface,
      definitions,
      snapshot,
    };
  }

  public async evaluate(request: ProbabilityAnalysisRequest): Promise<ProbabilityAnalysisResult> {
    const analyzed = await this.analyzeUnstored('evaluate', request);
    return this.store(
      analyzed.result,
      request.outputs ?? ['json'],
      false,
      request.signal,
      request.principal,
    );
  }

  public async sweep(request: ProbabilitySweepRequest): Promise<ProbabilityAnalysisResult> {
    const analyzed = await this.analyzeUnstored('sweep', request, { sweep: request.sweep });
    if (analyzed.result.operation === 'sweep' && analyzed.result.sweep !== undefined)
      return this.store(
        analyzed.result,
        request.outputs ?? ['json', 'sensitivity'],
        false,
        request.signal,
        request.principal,
      );
    const { defaultedRanges, ...sweep } = sweepSurface(
      analyzed.surface,
      request.scenarioSet.scenarios,
      analyzed.definitions,
      request.sweep,
      request.signal,
    );
    const result = this.buildResult(
      'sweep',
      analyzed.result.metadata,
      analyzed.surface,
      analyzed.result.scenarios,
      {
        sweep,
        ...(defaultedRanges.length === 0
          ? {}
          : {
              diagnostics: [
                {
                  code: 'PROBABILITY_SWEEP_RANGE_DEFAULTED',
                  severity: 'info' as const,
                  category: 'configuration' as const,
                  message:
                    'No range or alternatives were declared for some sweep paths, so the requested steps were spread from zero to twice the current value; declare uncertainInputs to choose the range',
                  details: { ranges: defaultedRanges },
                },
              ],
            }),
        ...(request.acceptanceBands === undefined
          ? {}
          : { acceptanceBands: request.acceptanceBands }),
        ...(request.diagnosticThresholds === undefined
          ? {}
          : { diagnosticThresholds: request.diagnosticThresholds }),
      },
    );
    return this.store(
      result,
      request.outputs ?? ['json', 'sensitivity'],
      false,
      request.signal,
      request.principal,
    );
  }

  public async simulate(request: ProbabilitySimulationRequest): Promise<ProbabilityAnalysisResult> {
    const analyzed = await this.analyzeUnstored('simulate', request, {
      samples: request.samples,
      seed: request.seed,
      confidenceLevel: request.confidenceLevel,
      samplingMethod: request.samplingMethod ?? 'latin_hypercube',
    });
    if (analyzed.result.operation === 'simulate' && analyzed.result.simulation !== undefined)
      return this.store(
        analyzed.result,
        request.outputs ?? ['json', 'matrix'],
        false,
        request.signal,
        request.principal,
      );
    const simulation = simulateSurface(
      analyzed.surface,
      request.scenarioSet.scenarios,
      analyzed.definitions,
      request.samples,
      request.seed,
      request.confidenceLevel,
      request.samplingMethod ?? 'latin_hypercube',
      resolvedThresholds(request.diagnosticThresholds).rareOutcomeMinimumObservations,
      request.signal,
    );
    const scenarios = analyzed.result.scenarios.map((scenario, scenarioIndex) => {
      const summary = simulation.summaries.find(({ scenarioId }) => scenarioId === scenario.id);
      const sampledPaths = new Set(
        request.scenarioSet.scenarios[scenarioIndex]?.uncertainInputs?.map(({ path }) => path) ??
          [],
      );
      const unresolvedAfterSampling = (issue: ProbabilityUnresolved): boolean =>
        issue.path === undefined || !sampledPaths.has(issue.path);
      const candidates = scenario.candidates.map((candidate) => {
        const sampled = summary?.candidates.find(({ id }) => id === candidate.id);
        const remainingUnresolved = candidate.unresolved.filter(unresolvedAfterSampling);
        return sampled === undefined
          ? { ...candidate, unresolved: remainingUnresolved }
          : {
              ...candidate,
              supportLevel:
                remainingUnresolved.length === 0 &&
                (sampled.frequency !== undefined || sampled.timingSampleCount !== undefined)
                  ? ('sampled' as const)
                  : candidate.supportLevel,
              unresolved: remainingUnresolved,
              ...(sampled.frequency === undefined ? {} : { sampledFrequency: sampled.frequency }),
              ...(sampled.confidenceInterval === undefined
                ? {}
                : { confidenceInterval: sampled.confidenceInterval }),
              ...(sampled.timingQuantilesDays === undefined
                ? {}
                : { timingQuantilesDays: sampled.timingQuantilesDays }),
              ...(sampled.timingQuantileIntervals === undefined
                ? {}
                : { timingQuantileIntervals: sampled.timingQuantileIntervals }),
              ...(sampled.timingSampleCount === undefined
                ? {}
                : { timingSampleCount: sampled.timingSampleCount }),
              ...(sampled.timingEvaluations === undefined
                ? {}
                : { timingEvaluations: sampled.timingEvaluations }),
              ...(sampled.timingReservoirCapacity === undefined
                ? {}
                : { timingReservoirCapacity: sampled.timingReservoirCapacity }),
              ...(sampled.timingMethod === undefined ? {} : { timingMethod: sampled.timingMethod }),
              ...(sampled.timingConfidenceMethod === undefined
                ? {}
                : { timingConfidenceMethod: sampled.timingConfidenceMethod }),
            };
      });
      const supportLevel = candidates.some(({ supportLevel }) => supportLevel === 'unsupported')
        ? ('unsupported' as const)
        : candidates.some(({ supportLevel }) => supportLevel === 'external')
          ? ('external' as const)
          : candidates.some(({ supportLevel }) => supportLevel === 'bounded')
            ? ('bounded' as const)
            : candidates.some(({ supportLevel }) => supportLevel === 'sampled')
              ? ('sampled' as const)
              : scenario.supportLevel;
      return {
        ...scenario,
        supportLevel,
        candidates,
        unresolved: scenario.unresolved.filter(unresolvedAfterSampling),
      };
    });
    const result = this.buildResult(
      'simulate',
      analyzed.result.metadata,
      analyzed.surface,
      scenarios,
      {
        simulation: simulation.summaries,
        unresolved: simulation.unresolved,
        ...(request.acceptanceBands === undefined
          ? {}
          : { acceptanceBands: request.acceptanceBands }),
        ...(request.diagnosticThresholds === undefined
          ? {}
          : { diagnosticThresholds: request.diagnosticThresholds }),
      },
    );
    return this.store(
      result,
      request.outputs ?? ['json', 'matrix'],
      false,
      request.signal,
      request.principal,
    );
  }

  public async sequence(request: ProbabilitySequenceRequest): Promise<ProbabilityAnalysisResult> {
    request.signal?.throwIfAborted();
    const snapshot = await this.scan(request, [], 'none');
    const surface = customSurface(request.customPoolManifest, snapshot.revision);
    const gameVersionVerification = await this.verifyGameVersion(request, 'custom_weighted_pool');
    const metadata = this.metadata(
      request,
      snapshot,
      surface,
      request.scenarioSet,
      request.customPoolManifest.candidates.map(({ id }) => id),
      gameVersionVerification,
      {
        operation: 'sequence',
        manifest: request.customPoolManifest,
        horizonDays: request.horizonDays,
        maxSteps: request.maxSteps,
        samples: request.samples,
        seed: request.seed,
        confidenceLevel: request.confidenceLevel,
        acceptanceBands: request.acceptanceBands,
        diagnosticThresholds: request.diagnosticThresholds,
      },
    );
    const cached = this.state.byCacheKey.get(metadata.cacheKey);
    if (cached !== undefined) return cached;
    const [scenario] = request.scenarioSet.scenarios;
    if (scenario === undefined)
      throw new ServiceError(
        'PROBABILITY_SCENARIO_REQUIRED',
        'Sequence analysis requires one scenario',
      );
    const sequence = analyzeSequence(
      request.customPoolManifest,
      scenario,
      request.horizonDays,
      request.maxSteps,
      request.samples,
      request.seed,
      request.confidenceLevel,
      request.signal,
    );
    const scenarios = [
      {
        id: scenario.id,
        ...(scenario.label === undefined ? {} : { label: scenario.label }),
        ...(scenario.prevalence === undefined ? {} : { prevalence: scenario.prevalence }),
        poolComplete: true,
        supportLevel:
          sequence.summary.method === 'seeded_monte_carlo'
            ? ('sampled' as const)
            : sequence.summary.method === 'bounded_beam'
              ? ('bounded' as const)
              : ('exact' as const),
        candidates: request.customPoolManifest.candidates.map((candidate) => ({
          id: candidate.id,
          eligibility: 'true' as const,
          supportLevel:
            sequence.summary.method === 'seeded_monte_carlo'
              ? ('sampled' as const)
              : sequence.summary.method === 'bounded_beam'
                ? ('bounded' as const)
                : ('exact' as const),
          rawValue:
            typeof candidate.weight === 'number'
              ? {
                  numerator: String(candidate.weight),
                  denominator: '1',
                  decimal: String(candidate.weight),
                  value: candidate.weight,
                }
              : null,
          rank: null,
          trace: [],
          provenance: surface.candidates.find(({ id }) => id === candidate.id)!.provenance,
          unresolved: [],
        })),
        horizonDays: request.horizonDays,
        summary: {
          topOutcomes: sequence.summary.candidates
            .slice()
            .sort(
              (left, right) =>
                right.nextSelectionProbability - left.nextSelectionProbability ||
                left.id.localeCompare(right.id),
            )
            .slice(0, 3)
            .map(({ id }) => id),
          bottomEligibleOutcomes: sequence.summary.candidates
            .slice()
            .sort(
              (left, right) =>
                left.nextSelectionProbability - right.nextSelectionProbability ||
                left.id.localeCompare(right.id),
            )
            .slice(0, 3)
            .map(({ id }) => id),
          impossibleOutcomes: sequence.summary.candidates
            .filter(({ everSelectedProbability }) => everSelectedProbability === 0)
            .map(({ id }) => id),
          unresolvedOutcomes: [],
          dominantFactors: [],
        },
        unresolved: sequence.unresolved,
      },
    ];
    const result = this.buildResult('sequence', metadata, surface, scenarios, {
      sequence: sequence.summary,
      unresolved: sequence.unresolved,
      ...(request.acceptanceBands === undefined
        ? {}
        : { acceptanceBands: request.acceptanceBands }),
      ...(request.diagnosticThresholds === undefined
        ? {}
        : { diagnosticThresholds: request.diagnosticThresholds }),
    });
    return this.store(
      result,
      request.outputs ?? ['json', 'sequence'],
      false,
      request.signal,
      request.principal,
    );
  }

  public async compare(request: ProbabilityCompareRequest): Promise<ProbabilityAnalysisResult> {
    const manifestMode =
      request.beforeManifest !== undefined || request.afterManifest !== undefined;
    if (manifestMode !== (request.before === undefined && request.after === undefined))
      throw new ServiceError(
        'PROBABILITY_COMPARE_INPUT_AMBIGUOUS',
        'Compare either before/after sources or beforeManifest/afterManifest',
      );
    if (
      manifestMode &&
      (request.beforeManifest === undefined || request.afterManifest === undefined)
    )
      throw new ServiceError(
        'PROBABILITY_COMPARE_MANIFEST_REQUIRED',
        'Custom-pool comparison requires both beforeManifest and afterManifest',
      );
    if (!manifestMode && (request.before === undefined || request.after === undefined))
      throw new ServiceError(
        'PROBABILITY_COMPARE_SOURCE_REQUIRED',
        'Source comparison requires both before and after',
      );
    const before = manifestMode
      ? await this.analyzeUnstored('evaluate', {
          ...request,
          customPoolManifest: request.beforeManifest!,
        })
      : await this.analyzeUnstored('evaluate', { ...request, source: request.before! });
    const after = manifestMode
      ? await this.analyzeUnstored('evaluate', {
          ...request,
          customPoolManifest: request.afterManifest!,
          refresh: false,
        })
      : await this.analyzeUnstored('evaluate', {
          ...request,
          source: request.after!,
          refresh: false,
        });
    const metadata = {
      ...after.result.metadata,
      cacheKey: hashCanonical({
        operation: 'compare',
        before: before.result.metadata.cacheKey,
        after: after.result.metadata.cacheKey,
      }),
    };
    const cached = this.state.byCacheKey.get(metadata.cacheKey);
    if (cached !== undefined) return cached;
    const comparison = compareProbabilityResults(
      before.result,
      after.result,
      request.acceptanceBands,
    );
    const result = this.buildResult('compare', metadata, after.surface, after.result.scenarios, {
      comparison,
      unresolved: [...before.result.unresolved, ...after.result.unresolved],
      ...(request.acceptanceBands === undefined
        ? {}
        : { acceptanceBands: request.acceptanceBands }),
      ...(request.diagnosticThresholds === undefined
        ? {}
        : { diagnosticThresholds: request.diagnosticThresholds }),
    });
    return this.store(
      result,
      request.outputs ?? ['json', 'comparison'],
      false,
      request.signal,
      request.principal,
    );
  }

  public async render(request: ProbabilityRenderRequest): Promise<ProbabilityAnalysisResult> {
    const result =
      this.state.byId.get(request.analysisId) ?? (await this.retainedAnalysis(request));
    if (result.metadata.workspaceId !== request.workspaceId)
      throw new ServiceError(
        'PROBABILITY_ANALYSIS_WORKSPACE_MISMATCH',
        'Analysis belongs to a different workspace',
      );
    if (
      request.expectedScenarioHash !== undefined &&
      request.expectedScenarioHash !== result.metadata.scenarioHash
    ) {
      const stale: ProbabilityAnalysisResult = {
        ...result,
        status: 'stale',
        operation: 'render',
        diagnostics: [
          ...result.diagnostics,
          {
            code: 'PROBABILITY_SCENARIO_STALE',
            severity: 'warning',
            category: 'validation',
            message:
              'The expected scenario hash does not match this cached analysis; run analysis for the current scenario set before rendering',
            details: {
              expectedScenarioHash: request.expectedScenarioHash,
              analysisScenarioHash: result.metadata.scenarioHash,
            },
          },
        ],
      };
      return this.store(stale, ['json'], false, request.signal, request.principal);
    }
    await this.verifyGameVersion(request, result.adapter.id);
    const snapshot =
      result.metadata.sourceScope === undefined || result.metadata.sourceScope === 'none'
        ? undefined
        : await this.scan(
            request,
            result.metadata.sourcePaths ?? [],
            result.metadata.sourceScope === 'shared' ? 'shared' : 'domain',
          );
    if (snapshot !== undefined && snapshot.revision !== result.metadata.sourceRevision) {
      const stale: ProbabilityAnalysisResult = {
        ...result,
        status: 'stale',
        operation: 'render',
        diagnostics: [
          ...result.diagnostics,
          {
            code: 'PROBABILITY_ANALYSIS_STALE',
            severity: 'warning',
            category: 'validation',
            message:
              'Workspace sources changed after this analysis; run the analysis again before rendering',
            details: {
              analysisRevision: result.metadata.sourceRevision,
              currentRevision: snapshot.revision,
            },
          },
        ],
      };
      return this.store(stale, ['json'], false, request.signal, request.principal);
    }
    const scenarioIds = new Set(request.filter?.scenarioIds ?? []);
    const candidateIds = new Set(request.filter?.candidateIds ?? []);
    const sourcePaths = new Set(
      (request.filter?.sourcePaths ?? []).map((value) => value.replaceAll('\\', '/').toLowerCase()),
    );
    const metrics = new Set(request.filter?.metrics ?? []);
    const offset = request.filter?.offset ?? 0;
    const limit = request.filter?.limit ?? 10_000;
    const filteredScenarios = result.scenarios
      .filter(({ id }) => scenarioIds.size === 0 || scenarioIds.has(id))
      .map((scenario) => ({
        ...scenario,
        candidates: scenario.candidates
          .filter(
            (candidate) =>
              (candidateIds.size === 0 || candidateIds.has(candidate.id)) &&
              (sourcePaths.size === 0 ||
                candidate.provenance.some(({ path }) =>
                  sourcePaths.has(path.replaceAll('\\', '/').toLowerCase()),
                )),
          )
          .slice(offset, offset + limit)
          .map((candidate) => filterCandidateMetrics(candidate, metrics)),
      }));
    const severities = new Set(request.filter?.diagnosticSeverities ?? []);
    const filtered: ProbabilityAnalysisResult = {
      ...result,
      operation: 'render',
      scenarios: filteredScenarios,
      diagnostics: result.diagnostics.filter(
        ({ severity }) => severities.size === 0 || severities.has(severity),
      ),
    };
    return this.store(
      filtered,
      ['json', ...request.outputs],
      request.includeHtml,
      request.signal,
      request.principal,
    );
  }
}
