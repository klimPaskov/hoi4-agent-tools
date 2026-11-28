import { z } from 'zod/v4';
import { callEngineOperation } from '../core/engine-operation.js';
import type { ScanSnapshot } from '../core/engine.js';
import type { ScannedFile } from '../core/scanner.js';
import type {
  AdapterDescriptor,
  ComparisonSummary,
  CustomWeightedPoolManifest,
  ProbabilityAcceptanceBand,
  ProbabilityAdapterId,
  ProbabilityAnalysisResult,
  ProbabilitySamplingMethod,
  ProbabilityScenario,
  ProbabilityScenarioSet,
  ProbabilitySourceInput,
  ProbabilitySourceProvenance,
  ProbabilityUnresolved,
  ScenarioAnalysis,
  SequenceSummary,
  SimulationSummary,
  SweepPoint,
} from './model.js';

/**
 * The probability analysis on the Rust engine (ADR 0089, packet P7). The engine reads the
 * scanned files itself from the metadata sent here, parses them, discovers the weighted surface
 * and evaluates the scenarios; the TypeScript service keeps the scan, the result assembly, the
 * caches, rendering and artifacts. A refusal keeps its service error code and details.
 */

export function wireFile(file: ScannedFile): Record<string, unknown> {
  return {
    absolutePath: file.absolutePath,
    displayPath: file.displayPath,
    relativePath: file.relativePath,
    rootKind: file.rootKind,
    loadOrder: file.loadOrder,
    size: Math.trunc(file.size),
    modifiedMs: Math.trunc(file.modifiedMs),
    sha256: file.sha256,
    ...(file.shadowedBy === undefined ? {} : { shadowedBy: file.shadowedBy }),
  };
}

export interface SurfaceCandidateSummary {
  id: string;
  sourceKind: string;
  provenance: ProbabilitySourceProvenance[];
  hasEligibility: boolean;
  hasWeightBlock: boolean;
  requiredInputs: string[];
  referencedProvenance: ProbabilitySourceProvenance[];
  analysisSupport:
    'requires_scenario' | 'unresolved_source' | 'score_only' | 'requires_complete_pool' | 'exact';
}

/** The weighted surface as the engine reports it: the inspection form, without syntax trees. */
export interface SurfaceSummary {
  id: string;
  adapter: AdapterDescriptor;
  poolComplete: boolean;
  sourceRevision: string;
  sourceHash: string;
  filesScanned: string[];
  candidateCount: number;
  candidates: SurfaceCandidateSummary[];
  requiredInputs: string[];
  unsupported: ProbabilityUnresolved[];
}

export interface WeightedSurfaceInventoryEntry {
  adapterId: ProbabilityAdapterId;
  candidateCount: number;
  identifierMatchCount: number;
  candidatePoolMatchCount: number;
  exampleCandidateIds: string[];
  candidateCatalog: Array<{ id: string; provenance: ProbabilitySourceProvenance[] }>;
  sourcePaths: string[];
}

export interface WeightedSurfaceInventory {
  sourceRevision: string;
  sourceHash: string;
  filesScanned: string[];
  adapters: WeightedSurfaceInventoryEntry[];
}

export interface SweepRequest {
  paths: string[];
  steps: number;
  pairwise: boolean;
  findRankReversals: boolean;
}

export interface DefaultedSweepRange {
  scenarioId: string;
  path: string;
  current: number;
  min: number;
  max: number;
}

export interface SourceSelector {
  source?: ProbabilitySourceInput | undefined;
  candidatePool: readonly string[];
  adapter?: ProbabilityAdapterId | undefined;
  customPoolManifest?: CustomWeightedPoolManifest | undefined;
  sourceHash?: string | undefined;
}

function selection(snapshot: ScanSnapshot, selector: SourceSelector): Record<string, unknown> {
  return {
    files: snapshot.files.map(wireFile),
    revision: snapshot.revision,
    ...(selector.source === undefined ? {} : { source: selector.source }),
    candidatePool: selector.candidatePool,
    ...(selector.adapter === undefined ? {} : { adapter: selector.adapter }),
    ...(selector.customPoolManifest === undefined
      ? {}
      : { customPoolManifest: selector.customPoolManifest, sourceHash: selector.sourceHash }),
  };
}

/** A whole-domain analysis can take minutes; the default request timeout is two. */
const ANALYSIS_TIMEOUT_MS = 600_000;

/** One engine call whose answer is the JSON payload: a response header line is bounded. */
async function callJson(
  op: string,
  body: Record<string, unknown>,
  signal: AbortSignal | undefined,
): Promise<Record<string, unknown>> {
  const { payload } = await callEngineOperation({
    op,
    body,
    result: z.looseObject({ format: z.literal('json') }),
    options: { timeoutMs: ANALYSIS_TIMEOUT_MS, ...(signal === undefined ? {} : { signal }) },
  });
  return JSON.parse(payload.toString('utf8')) as Record<string, unknown>;
}

/** `inventoryWeightedSurfaces` on the engine. */
export async function inventoryOnEngine(
  snapshot: ScanSnapshot,
  selector: SourceSelector,
  signal?: AbortSignal,
): Promise<WeightedSurfaceInventory> {
  const result = await callJson('probability.inventory', selection(snapshot, selector), signal);
  return result as unknown as WeightedSurfaceInventory;
}

/** `resolveSourceBackedAdapter` and `discoverWeightedSurface` on the engine. */
export async function surfaceOnEngine(
  snapshot: ScanSnapshot,
  selector: SourceSelector,
  signal?: AbortSignal,
): Promise<{ adapter: ProbabilityAdapterId; surface: SurfaceSummary }> {
  const result = await callJson('probability.surface', selection(snapshot, selector), signal);
  return result as unknown as { adapter: ProbabilityAdapterId; surface: SurfaceSummary };
}

/** The exact evaluation of every scenario against the discovered surface. */
export async function evaluateOnEngine(
  snapshot: ScanSnapshot,
  selector: SourceSelector,
  scenarios: readonly ProbabilityScenario[],
  horizonDays: number | undefined,
  signal?: AbortSignal,
): Promise<ScenarioAnalysis[]> {
  const result = await callJson(
    'probability.evaluate',
    {
      ...selection(snapshot, selector),
      scenarios,
      ...(horizonDays === undefined ? {} : { horizonDays }),
    },
    signal,
  );
  return result.scenarios as ScenarioAnalysis[];
}

export interface SweepOutcome {
  sweep: NonNullable<ProbabilityAnalysisResult['sweep']>;
  defaultedRanges: DefaultedSweepRange[];
}

/** `sweepSurface` on the engine. */
export async function sweepOnEngine(
  snapshot: ScanSnapshot,
  selector: SourceSelector,
  scenarios: readonly ProbabilityScenario[],
  sweep: SweepRequest,
  signal?: AbortSignal,
): Promise<SweepOutcome> {
  const result = await callJson(
    'probability.sweep',
    { ...selection(snapshot, selector), scenarios, ...sweep },
    signal,
  );
  return result as unknown as SweepOutcome;
}

export interface SimulationOutcome {
  summaries: SimulationSummary[];
  unresolved: ProbabilityUnresolved[];
}

/** `simulateSurface` on the engine. */
export async function simulateOnEngine(
  snapshot: ScanSnapshot,
  selector: SourceSelector,
  scenarios: readonly ProbabilityScenario[],
  parameters: {
    samples: number;
    seed: number;
    confidenceLevel: number;
    samplingMethod: ProbabilitySamplingMethod;
    rareOutcomeMinimumObservations: number;
  },
  signal?: AbortSignal,
): Promise<SimulationOutcome> {
  const result = await callJson(
    'probability.simulate',
    { ...selection(snapshot, selector), scenarios, ...parameters },
    signal,
  );
  return result as unknown as SimulationOutcome;
}

export interface SequenceOutcome {
  summary: SequenceSummary;
  unresolved: ProbabilityUnresolved[];
}

/** `analyzeSequence` on the engine. */
export async function sequenceOnEngine(
  manifest: CustomWeightedPoolManifest,
  scenario: ProbabilityScenario,
  parameters: {
    horizonDays: number;
    maxSteps: number;
    samples: number;
    seed: number;
    confidenceLevel: number;
  },
  signal?: AbortSignal,
): Promise<SequenceOutcome> {
  const result = await callJson(
    'probability.sequence',
    { manifest, scenario, ...parameters },
    signal,
  );
  return result as unknown as SequenceOutcome;
}

/** `customPoolScenarios` on the engine. */
export async function customPoolOnEngine(
  manifest: CustomWeightedPoolManifest,
  scenarioSet: ProbabilityScenarioSet,
  sourceRevision: string,
  sourceHash: string,
  signal?: AbortSignal,
): Promise<ScenarioAnalysis[]> {
  const result = await callJson(
    'probability.custom_pool',
    { manifest, scenarioSet, sourceRevision, sourceHash },
    signal,
  );
  return result.scenarios as ScenarioAnalysis[];
}

/** `compareProbabilityResults` on the engine. */
export async function compareOnEngine(
  before: ProbabilityAnalysisResult,
  after: ProbabilityAnalysisResult,
  acceptanceBands: readonly ProbabilityAcceptanceBand[] | undefined,
  signal?: AbortSignal,
): Promise<ComparisonSummary> {
  const side = (result: ProbabilityAnalysisResult): Record<string, unknown> => ({
    analysisId: result.analysisId,
    scenarioHash: result.metadata.scenarioHash,
    adapterId: result.metadata.adapterId,
    adapterVersion: result.metadata.adapterVersion,
    scenarios: result.scenarios,
  });
  const result = await callJson(
    'probability.compare',
    {
      before: side(before),
      after: side(after),
      ...(acceptanceBands === undefined ? {} : { acceptanceBands }),
    },
    signal,
  );
  return result as unknown as ComparisonSummary;
}

export type { SweepPoint };
