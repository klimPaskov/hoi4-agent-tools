import {
  CONTINENT_REFERENCE_SCRIPT_PATTERNS,
  MAP_REFERENCE_SCRIPT_PATTERNS,
  mapScriptConsistency,
} from './references.js';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { escapeFileGlob } from '../core/file-glob.js';
import {
  ArtifactStore,
  boundedSourceHashEvidence,
  publicArtifactLink,
  type ArtifactWrite,
  type StoredArtifact,
} from '../core/artifacts.js';
import type { ArtifactLink } from '../core/result.js';
import { canonicalJson, compareCodeUnits, hashCanonical, sha256Bytes } from '../core/canonical.js';
import { sortDiagnostics, type Diagnostic } from '../core/diagnostics.js';
import {
  diagnosticSeverityCounts,
  rollupRepeatedSoftDiagnostics,
} from '../core/diagnostic-rollup.js';
import { CoreEngine } from '../core/engine.js';
import { RenderBudget } from '../core/render-budget.js';
import { ServiceError } from '../core/result.js';
import type { ScannedFile } from '../core/scanner.js';
import { WorkspaceScanner } from '../core/scanner.js';
import {
  readDependenciesFromScannedFiles,
  type ProposedFileChange,
  type TransactionManager,
  type TransactionManifest,
} from '../core/transactions.js';
import { gameSupportedVersion, type WorkspaceResolver } from '../core/workspace.js';
import { PACKAGE_VERSION } from '../version.js';
import {
  MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT,
  MAP_SELECTED_OFFSET_BYTES,
  MAP_SELECTED_PIXEL_LIMIT,
} from './limits.js';
import {
  defaultMapSelectorValue,
  MapWorkspaceIndex,
  type ProvinceGeometry,
  type ProvinceRaster,
} from './model.js';
import {
  planMapOperationsAsync,
  type MapOperation,
  type MapOperationPlan,
  type PreparedReferenceWorld,
} from './operations.js';
import { prepareReferenceWorld, type LoadedReferenceWorld } from './reference-preparation.js';
import {
  buildImportArtifacts,
  buildImportReport,
  type ImportReport,
  type PreparedImport,
} from './reference-import.js';
import { buildGeographyArtifacts } from './geography/preview.js';
import {
  operationHasGeography,
  prepareGeography,
  type PreparedGeography,
} from './geography/preparation.js';
import { WORLD_OUTPUT_MANIFEST } from './world-outputs.js';
import { readLandmassMask } from './landmass-source.js';
import type { PreparedLandmassMask } from './landmass.js';
import type { ReferenceSourceEvidence } from '../core/bounded-source.js';
import { renderLook, type MapLookDetails } from './look.js';
import {
  renderMap,
  renderMapDiff,
  type MapDiffBundle,
  type MapDiffReviewContext,
  type MapRenderBundle,
  type MapRenderOptions,
} from './render.js';
import { mapValidationChecks, validateMapAsync, type MapValidationResult } from './validation.js';
import {
  MAP_BASELINE_DIAGNOSTIC_LIMIT,
  mapBaselineFingerprint,
  mapWriteFootprint,
  type MapWriteFootprint,
} from './baseline.js';
import { buildWorldPreviewArtifacts, generatedWorldOperationIds } from './world-preview.js';
import type { TerritoryReport } from './territory-operations.js';
import {
  evaluateTerritoryQuality,
  territoryAssignmentContent,
  territoryArtifactContent,
  type TerritoryQuality,
} from './territory-quality.js';

export interface MapScanSnapshot {
  workspaceId: string;
  revision: string;
  files: ScannedFile[];
  index: MapWorkspaceIndex;
  referenceSources?: ReferenceSourceEvidence[];
}

export interface MapPlanInput extends MapBaselineOptions {
  workspaceId: string;
  operations: MapOperation[];
  artifacts?: ArtifactLink[];
  principal?: string;
  signal?: AbortSignal;
}

export interface MapPlanResult {
  transaction: TransactionManifest;
  plan: MapOperationPlan;
  validation: MapValidationResult;
}

export interface StoredMapRender {
  bundle: MapRenderBundle;
  /** What the look layer drew, and what it did not. */
  look?: MapLookDetails;
  artifacts: StoredArtifact[];
  revision: string;
  filesScanned: string[];
}

export interface StoredMapDiff {
  bundle: MapDiffBundle;
  /** Absent when the sources hold no map to draw before the change, as for a new world. */
  beforeBundle?: MapRenderBundle;
  proposedBundle: MapRenderBundle;
  plan: MapOperationPlan;
  artifacts: StoredArtifact[];
  revision: string;
  filesScanned: string[];
}

export interface MapRewritePlanInput extends MapBaselineOptions {
  workspaceId: string;
  operations: MapOperation[];
  diffScale?: number;
  principal?: string;
  signal?: AbortSignal;
}

export interface MapRewritePlanResult extends MapPlanResult, StoredMapDiff {
  /** What the stated baseline did, when the write stated one (ADR 0090). */
  baseline?: MapStatedBaselineReport;
}

/**
 * Evidence of an imported reference: registered sheets, an exact or frame-fitted picture, or a
 * geography model beside the picture. Plain pictures keep their previous output.
 */
/** Names the way out of a write that only fails on the pre-existing findings of its map. */
export const MAP_BASELINE_REMEDY =
  'Call a full hoi4.map_inspect (no lookupOnly), then pass its baselineFingerprint to hoi4.map_rewrite as baselineFingerprint; pre-existing errors outside the write then stop blocking it';

/** Names the way out of a write whose stated baseline no longer matches the source. */
export const MAP_BASELINE_STALE_REMEDY =
  'The baselineFingerprint does not match the current map source (the source changed since it was taken, or it came from another map), so no pre-existing finding was set aside; call a full hoi4.map_inspect (no lookupOnly) again and pass its new baselineFingerprint';

/** The most frequent blocking codes of a refused map write, as `CODE x count` (issue 357). */
function blockingCodeSummary(diagnostics: readonly Diagnostic[]): string {
  const counts = new Map<string, number>();
  for (const { code } of diagnostics) counts.set(code, (counts.get(code) ?? 0) + 1);
  return [...counts]
    .sort(
      ([leftCode, left], [rightCode, right]) =>
        right - left || compareCodeUnits(leftCode, rightCode),
    )
    .slice(0, 6)
    .map(([code, count]) => `${code} x ${String(count)}`)
    .join(', ')
    .slice(0, 400);
}

/**
 * A map write refused by the transaction's diagnostic limit says what it counted and the way out
 * (issue 357): without a stated baseline, the remedy is to state one; with a stale baseline, the
 * remedy is to take a new one; with a matched baseline, the split of pre-existing and new blocking
 * findings, their most frequent codes, and what to change.
 */
function withBaselineRemedy(
  error: unknown,
  prepared: Pick<PreparedMapOperations, 'baseline' | 'plan' | 'validation'>,
): unknown {
  if (!(error instanceof ServiceError) || error.code !== 'TRANSACTION_STRUCTURE_LIMIT')
    return error;
  const { diagnostics, diagnosticsLimit } = error.details;
  if (
    typeof diagnostics !== 'number' ||
    typeof diagnosticsLimit !== 'number' ||
    diagnostics <= diagnosticsLimit ||
    // A new world replaces the whole map and has no baseline (ADR 0070).
    prepared.plan.operations.some((operation) => operation.kind === 'create_world')
  )
    return error;
  const hard = prepared.validation.diagnostics.filter(
    ({ severity }) => severity === 'error' || severity === 'blocker',
  );
  if (prepared.baseline === undefined)
    return new ServiceError(error.code, error.message, {
      ...error.details,
      baselineStated: false,
      blockingCodes: blockingCodeSummary(hard),
      remedy: MAP_BASELINE_REMEDY,
    });
  // A stale baseline counts every pre-existing finding as new, so the limit is reached first
  // and the refusal must say why.
  if (!prepared.baseline.matched)
    return new ServiceError(error.code, error.message, {
      ...error.details,
      baselineStated: true,
      baselineMatched: false,
      blockingCodes: blockingCodeSummary(hard),
      remedy: MAP_BASELINE_STALE_REMEDY,
    });
  const preExisting = hard.filter(
    ({ details }) => details?.attributionStatus === 'pre-existing-baseline',
  );
  const added = hard.filter(
    ({ details }) => details?.attributionStatus !== 'pre-existing-baseline',
  );
  const remedy =
    added.length > 0
      ? `The write itself adds ${String(added.length)} blocking findings (${blockingCodeSummary(added)}); fix the operation inputs, or split the change into smaller writes`
      : `Every blocking finding existed before the write, on objects it touches (${blockingCodeSummary(preExisting)}); fix those objects in a separate write first, or leave them untouched`;
  return new ServiceError(error.code, error.message, {
    ...error.details,
    baselineStated: true,
    preExistingDiagnostics: preExisting.length,
    newDiagnostics: added.length,
    blockingCodes: blockingCodeSummary(added.length > 0 ? added : preExisting),
    remedy: remedy.slice(0, 400),
  });
}

function importEvidence(
  operation: Extract<MapOperation, { kind: 'create_world' }>,
  loaded: LoadedReferenceWorld,
  geography: PreparedGeography | undefined,
): { prepared: PreparedImport; diagnostics: Diagnostic[] } | undefined {
  const reference = operation.reference;
  if (
    reference === undefined ||
    (loaded.registration === undefined &&
      geography === undefined &&
      reference.fit !== 'frame' &&
      reference.paletteMatch !== 'exact')
  )
    return undefined;
  const seed = operation.seed ?? 1;
  const built = buildImportReport({
    operationId: operation.id,
    surface: loaded.prepared.surface,
    seed,
    ...(loaded.registration === undefined ? {} : { registration: loaded.registration }),
    ...(geography === undefined ? {} : { geography: geography.geography }),
    ...(reference.agreement === undefined ? {} : { thresholds: reference.agreement }),
  });
  return {
    diagnostics: built.diagnostics,
    prepared: {
      report: built.report,
      surface: loaded.prepared.surface,
      ...(loaded.previewBytes === undefined ? {} : { registered: loaded.previewBytes }),
      ...(geography === undefined ? {} : { geography: geography.geography }),
      seed,
      sourceHashes: Object.fromEntries(
        [...loaded.images.map(({ source }) => source), ...loaded.documents].map((evidence) => [
          evidence.displayPath,
          evidence.sha256,
        ]),
      ),
    },
  };
}

interface PreparedMapOperations {
  snapshot: MapScanSnapshot;
  plan: MapOperationPlan;
  validation: MapValidationResult;
  referenceImages: Array<{ operationId: string; bytes: Buffer; source: ReferenceSourceEvidence }>;
  geography: PreparedGeography[];
  territory: { reports: TerritoryReport[]; quality: TerritoryQuality | undefined };
  /** Evidence of imported references: sheets, exact or frame-fitted pictures, or a model beside them. */
  imports: PreparedImport[];
  /** The stated baseline of the write, when the caller gave one (ADR 0090). */
  baseline?: MapStatedBaselineReport;
}

/** What a stated baseline did to a write (ADR 0090). */
export interface MapStatedBaselineReport {
  /** The fingerprint the caller stated. */
  stated: string;
  /** Whether it equals the fingerprint of the current source; when not, the write is refused. */
  matched: boolean;
  /** Pre-existing errors outside the write's footprint that no longer block it. */
  accepted: number;
  /** Pre-existing errors inside the footprint, which still block. */
  insideFootprint: number;
}

/** Options of a map write with a stated baseline. */
export interface MapBaselineOptions {
  /** The fingerprint a prior full validation of the untouched source returned. */
  baselineFingerprint?: string;
}

export interface MapValidationAttributionInput {
  diagnostics: readonly Diagnostic[];
  operations: ReadonlyArray<MapOperationPlan['operations'][number]>;
  changes: readonly Pick<ProposedFileChange, 'relativePath' | 'operationIds'>[];
  baselineDiagnostics?: readonly Diagnostic[];
  /**
   * The footprint of a write whose stated baseline matched (ADR 0090): a pre-existing error
   * outside it no longer blocks. Without it every pre-existing error blocks, as before.
   */
  acceptedBaseline?: MapWriteFootprint;
}

export type ProvinceGeometryRowRun = readonly [y: number, startX: number, endXExclusive: number];

export interface ProvinceGeometryRowRuns {
  provinceId: number;
  pixelCount: number;
  bounds: {
    minX: number;
    minY: number;
    maxXExclusive: number;
    maxYExclusive: number;
  };
  rowRunCount: number;
  rowRuns: ProvinceGeometryRowRun[];
}

export interface ProvinceGeometryRowRunExport {
  width: number;
  height: number;
  requestedProvinceIds: number[];
  unknownProvinceIds: number[];
  missingGeometryProvinceIds: number[];
  pixelCount: number;
  rowRunCount: number;
  provinces: ProvinceGeometryRowRuns[];
}

export interface ProvinceGeometryExportSource {
  definitionsById: ReadonlyMap<number, unknown>;
  raster: Pick<ProvinceRaster, 'width' | 'height' | 'provinceIds' | 'geometry'> | undefined;
}

function compareNumbers(left: number, right: number): number {
  return left - right;
}

function exactGeometryBounds(geometry: ProvinceGeometry): ProvinceGeometryRowRuns['bounds'] {
  return {
    minX: geometry.minX,
    minY: geometry.minY,
    maxXExclusive: geometry.maxX + 1,
    maxYExclusive: geometry.maxY + 1,
  };
}

function assertProvinceGeometryExportPixelBudget(pixelCount: number): void {
  if (!Number.isSafeInteger(pixelCount) || pixelCount < 0) {
    throw new ServiceError(
      'MAP_SELECTED_PIXEL_BUDGET_BLOCKED',
      'Province geometry export declares an invalid selected-pixel count',
      {
        source: 'Province geometry export',
        selectedPixels: pixelCount,
        maximumSelectedPixels: MAP_SELECTED_PIXEL_LIMIT,
      },
    );
  }
  if (pixelCount > MAP_SELECTED_PIXEL_LIMIT) {
    throw new ServiceError(
      'MAP_SELECTED_PIXEL_BUDGET_BLOCKED',
      'Province geometry export exceeds the fixed selected-pixel memory budget',
      {
        source: 'Province geometry export',
        selectedPixels: pixelCount,
        maximumSelectedPixels: MAP_SELECTED_PIXEL_LIMIT,
        maximumOffsetBytes: MAP_SELECTED_PIXEL_LIMIT * MAP_SELECTED_OFFSET_BYTES,
      },
    );
  }
}

/**
 * Export maximal, canonical row runs from the same raster used by map rewrites.
 * Runs are collected in raster order, so every province's tuples are sorted by
 * y and then startX without a second, memory-heavy sort.
 */
export async function exportProvinceGeometryRowRuns(
  source: ProvinceGeometryExportSource,
  provinceIds: readonly number[],
  signal?: AbortSignal,
): Promise<ProvinceGeometryRowRunExport> {
  signal?.throwIfAborted();
  if (provinceIds.length > MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT) {
    throw new ServiceError(
      'MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT',
      `Province geometry inspection accepts at most ${MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT} IDs`,
      {
        requestedProvinceCount: provinceIds.length,
        maximumProvinceCount: MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT,
      },
    );
  }
  if (provinceIds.some((provinceId) => !Number.isSafeInteger(provinceId) || provinceId < 0)) {
    throw new ServiceError(
      'MAP_PROVINCE_GEOMETRY_SELECTOR_INVALID',
      'Province geometry inspection IDs must be non-negative safe integers',
    );
  }
  const raster = source.raster;
  if (raster === undefined) {
    throw new ServiceError(
      'MAP_PROVINCE_BITMAP_MISSING',
      'Exact province geometry inspection requires provinces.bmp',
    );
  }

  const requestedProvinceIds = [...new Set(provinceIds)].sort(compareNumbers);
  const unknownProvinceIds = requestedProvinceIds.filter(
    (provinceId) => !source.definitionsById.has(provinceId),
  );
  const missingGeometryProvinceIds = requestedProvinceIds.filter(
    (provinceId) => source.definitionsById.has(provinceId) && !raster.geometry.has(provinceId),
  );
  const exportableProvinceIds = requestedProvinceIds.filter(
    (provinceId) => source.definitionsById.has(provinceId) && raster.geometry.has(provinceId),
  );
  let pixelCount = 0;
  for (const provinceId of exportableProvinceIds) {
    const geometry = raster.geometry.get(provinceId);
    if (geometry === undefined) continue;
    pixelCount += geometry.pixelCount;
    assertProvinceGeometryExportPixelBudget(pixelCount);
  }

  const rowRunsByProvince = new Map<number, ProvinceGeometryRowRun[]>(
    exportableProvinceIds.map((provinceId) => [provinceId, []]),
  );
  const observedPixelCounts = new Map<number, number>(
    exportableProvinceIds.map((provinceId) => [provinceId, 0]),
  );
  for (let y = 0; y < raster.height; y += 1) {
    if (y % 32 === 0) {
      await new Promise<void>((resolve) => setImmediate(resolve));
      signal?.throwIfAborted();
    }
    let x = 0;
    while (x < raster.width) {
      const provinceId = raster.provinceIds[y * raster.width + x] ?? -1;
      const startX = x;
      x += 1;
      while (x < raster.width && (raster.provinceIds[y * raster.width + x] ?? -1) === provinceId) {
        x += 1;
      }
      const runs = rowRunsByProvince.get(provinceId);
      if (runs === undefined) continue;
      runs.push([y, startX, x]);
      observedPixelCounts.set(provinceId, (observedPixelCounts.get(provinceId) ?? 0) + x - startX);
    }
  }
  signal?.throwIfAborted();

  const provinces = exportableProvinceIds.map((provinceId) => {
    const geometry = raster.geometry.get(provinceId);
    if (geometry === undefined) {
      throw new ServiceError(
        'MAP_RASTER_GEOMETRY_MISMATCH',
        'Province geometry disappeared during exact row-run export',
        { provinceId },
      );
    }
    const observedPixelCount = observedPixelCounts.get(provinceId) ?? 0;
    if (observedPixelCount !== geometry.pixelCount) {
      throw new ServiceError(
        'MAP_RASTER_GEOMETRY_MISMATCH',
        'Exact province row runs do not match the indexed province pixel count',
        {
          provinceId,
          expectedPixelCount: geometry.pixelCount,
          observedPixelCount,
        },
      );
    }
    const rowRuns = rowRunsByProvince.get(provinceId) ?? [];
    return {
      provinceId,
      pixelCount: observedPixelCount,
      bounds: exactGeometryBounds(geometry),
      rowRunCount: rowRuns.length,
      rowRuns,
    };
  });

  return {
    width: raster.width,
    height: raster.height,
    requestedProvinceIds,
    unknownProvinceIds,
    missingGeometryProvinceIds,
    pixelCount,
    rowRunCount: provinces.reduce((count, province) => count + province.rowRunCount, 0),
    provinces,
  };
}

const provinceOperationKinds = new Set([
  'split_province',
  'create_province',
  'merge_provinces',
  'remove_province',
  'update_province_definition',
  'renumber_map_entity',
  'add_normal_adjacency',
  'remove_normal_adjacency',
]);
const stateOperationKinds = new Set([
  'move_state_provinces',
  'update_state',
  'split_state',
  'create_state',
  'merge_states',
  ...provinceOperationKinds,
]);

function normalizedDiagnosticPath(value: string): string | undefined {
  const normalized = value.replaceAll('\\', '/');
  const displayPath = /^(?:mod|dependency|game|fixture):(.*)$/u.exec(normalized)?.[1];
  const candidate = displayPath ?? normalized;
  if (
    candidate.length === 0 ||
    candidate.includes('://') ||
    !candidate.includes('/') ||
    candidate.startsWith('/')
  ) {
    return undefined;
  }
  return candidate.replace(/^\.\//u, '').toLowerCase();
}

function diagnosticPaths(diagnostic: Diagnostic): Set<string> {
  const paths = new Set<string>();
  const add = (value: string): void => {
    const normalized = normalizedDiagnosticPath(value);
    if (normalized !== undefined) paths.add(normalized);
  };
  if (diagnostic.location !== undefined) add(diagnostic.location.path);
  for (const related of diagnostic.related ?? []) add(related.path);
  const visit = (value: unknown): void => {
    if (typeof value === 'string') {
      add(value);
      return;
    }
    if (Array.isArray(value)) {
      for (const entry of value) visit(entry);
      return;
    }
    if (value !== null && typeof value === 'object') {
      for (const entry of Object.values(value as Record<string, unknown>)) visit(entry);
    }
  };
  visit(diagnostic.details);
  return paths;
}

function diagnosticFingerprint(diagnostic: Diagnostic): string {
  return hashCanonical({
    code: diagnostic.code,
    message: diagnostic.message,
    path:
      diagnostic.location === undefined
        ? null
        : (normalizedDiagnosticPath(diagnostic.location.path) ?? diagnostic.location.path),
    symbol: diagnostic.location?.symbol ?? null,
  });
}

function operationKindsForDiagnostic(code: string): ReadonlySet<string> | undefined {
  if (
    code.startsWith('MAP_BMP_') ||
    code.startsWith('MAP_BITMAP_') ||
    code.startsWith('MAP_PROVINCES_') ||
    code.startsWith('MAP_DEFINITION_') ||
    code.startsWith('MAP_PROVINCE_ID_') ||
    code.startsWith('MAP_PROVINCE_COLOR_') ||
    code.startsWith('MAP_PROVINCE_TOO_') ||
    code.startsWith('MAP_PROVINCE_LARGE_') ||
    code.startsWith('MAP_PROVINCE_DISCONNECTED_') ||
    code.startsWith('MAP_PROVINCE_THIN_') ||
    code.startsWith('MAP_COASTAL_') ||
    code.startsWith('MAP_LAND_CONTINENT_') ||
    code.startsWith('MAP_SEA_TERRAIN_') ||
    code.startsWith('MAP_LAKE_TERRAIN_') ||
    code.startsWith('MAP_DIMENSIONS_') ||
    code.startsWith('MAP_AREA_') ||
    code.startsWith('MAP_INVALID_X_') ||
    code.startsWith('MAP_PIXELS_')
  ) {
    return provinceOperationKinds;
  }
  if (
    code.startsWith('MAP_STATE_') ||
    code.startsWith('MAP_NEW_STATE_') ||
    code.startsWith('MAP_LAND_PROVINCE_STATE_') ||
    code.startsWith('MAP_PROVINCE_STATE_') ||
    code.startsWith('MAP_SEA_PROVINCE_IN_STATE') ||
    code.startsWith('MAP_LAKE_PROVINCE_IN_STATE') ||
    code.startsWith('MAP_VICTORY_POINT_') ||
    code.startsWith('MAP_PROVINCE_BUILDING_')
  ) {
    return stateOperationKinds;
  }
  if (
    code.startsWith('MAP_STRATEGIC_REGION_') ||
    code.startsWith('MAP_REGION_') ||
    code.startsWith('MAP_PROVINCE_REGION_')
  ) {
    return new Set(['move_region_provinces', ...provinceOperationKinds]);
  }
  if (
    code.startsWith('MAP_ADJACENCY_') ||
    code.startsWith('MAP_IMPASSABLE_') ||
    code.startsWith('MAP_SEA_ADJACENCY_')
  ) {
    return new Set([
      'add_adjacency',
      'remove_adjacency',
      'add_normal_adjacency',
      'remove_normal_adjacency',
      ...provinceOperationKinds,
    ]);
  }
  if (code.startsWith('MAP_SUPPLY_NODE_'))
    return new Set(['add_supply_node', 'remove_supply_node', ...provinceOperationKinds]);
  if (code.startsWith('MAP_RAILWAY_'))
    return new Set(['add_railway', 'remove_railway', ...provinceOperationKinds]);
  if (code.startsWith('MAP_BUILDING_') || code.startsWith('MAP_PORT_'))
    return new Set([
      'upsert_building_position',
      'remove_building_position',
      ...stateOperationKinds,
    ]);
  if (code.startsWith('MAP_UNIT_POSITION_'))
    return new Set(['upsert_unit_position', 'remove_unit_position', ...provinceOperationKinds]);
  if (code.startsWith('MAP_WEATHER_'))
    return new Set(['upsert_weather_position', 'remove_weather_position', 'move_region_provinces']);
  if (code.startsWith('MAP_ENTITY_LOCATOR_')) return new Set(['update_entity_locator']);
  return undefined;
}

/**
 * Bind every post-operation validation error to the last manifest operation
 * that owns its changed source. Pre-existing or otherwise unowned errors gain
 * an explicit blocking ownership diagnostic rather than being guessed.
 */
export function attributeMapValidationDiagnostics(
  input: MapValidationAttributionInput,
): Diagnostic[] {
  const order = new Map(input.operations.map(({ id }, index) => [id, index]));
  const operationKinds = new Map(input.operations.map(({ id, kind }) => [id, kind]));
  const changedOperationIds = new Set(input.changes.flatMap(({ operationIds }) => operationIds));
  const ownersByPath = new Map<string, Set<string>>();
  for (const change of input.changes) {
    const relativePath = change.relativePath.replaceAll('\\', '/').toLowerCase();
    const owners = ownersByPath.get(relativePath) ?? new Set<string>();
    for (const operationId of change.operationIds) owners.add(operationId);
    ownersByPath.set(relativePath, owners);
  }
  const baselineErrors = new Set(
    (input.baselineDiagnostics ?? [])
      .filter(({ severity }) => severity === 'error' || severity === 'blocker')
      .map(diagnosticFingerprint),
  );
  const attributed: Diagnostic[] = [];
  for (const diagnostic of input.diagnostics) {
    if (
      diagnostic.operationId !== undefined ||
      (diagnostic.severity !== 'error' && diagnostic.severity !== 'blocker')
    ) {
      attributed.push(diagnostic);
      continue;
    }
    const fingerprint = diagnosticFingerprint(diagnostic);
    if (
      baselineErrors.has(fingerprint) &&
      input.acceptedBaseline !== undefined &&
      !input.acceptedBaseline.touches(diagnostic, diagnosticPaths(diagnostic))
    ) {
      // A stated baseline leaves this pre-existing error in place: it is reported, not blocking.
      attributed.push({
        ...diagnostic,
        severity: 'warning',
        details: {
          ...diagnostic.details,
          attributionStatus: 'accepted-baseline',
          baselineSeverity: diagnostic.severity,
        },
      });
      continue;
    }
    if (baselineErrors.has(fingerprint)) {
      attributed.push({
        ...diagnostic,
        details: { ...diagnostic.details, attributionStatus: 'pre-existing-baseline' },
      });
      attributed.push({
        code: 'MAP_VALIDATION_OPERATION_UNOWNED',
        severity: 'blocker',
        category: 'validation',
        message: `${diagnostic.code} already existed before the manifest and has no originating operation`,
        ...(diagnostic.location === undefined ? {} : { location: diagnostic.location }),
        ...(diagnostic.related === undefined ? {} : { related: diagnostic.related }),
        details: {
          sourceDiagnosticCode: diagnostic.code,
          sourceDiagnosticFingerprint: fingerprint,
          attributionStatus: 'pre-existing-baseline',
        },
      });
      continue;
    }
    const pathCandidates = new Set<string>();
    for (const diagnosticPath of diagnosticPaths(diagnostic)) {
      for (const owner of ownersByPath.get(diagnosticPath) ?? []) pathCandidates.add(owner);
    }
    const allowedKinds = operationKindsForDiagnostic(diagnostic.code);
    const familyCandidates = new Set(
      [...changedOperationIds].filter((operationId) => {
        const kind = operationKinds.get(operationId);
        return kind !== undefined && allowedKinds?.has(kind) === true;
      }),
    );
    let candidates = pathCandidates;
    if (pathCandidates.size > 0 && familyCandidates.size > 0) {
      const intersection = new Set(
        [...pathCandidates].filter((operationId) => familyCandidates.has(operationId)),
      );
      if (intersection.size > 0) candidates = intersection;
    } else if (pathCandidates.size === 0 && familyCandidates.size > 0) {
      candidates = familyCandidates;
    } else if (pathCandidates.size === 0 && changedOperationIds.size === 1) {
      candidates = new Set(changedOperationIds);
    }
    const orderedCandidates = [...candidates].sort(
      (left, right) =>
        (order.get(left) ?? -1) - (order.get(right) ?? -1) || compareCodeUnits(left, right),
    );
    const owner = orderedCandidates.at(-1);
    if (owner !== undefined) {
      attributed.push({
        ...diagnostic,
        operationId: owner,
        details: {
          ...diagnostic.details,
          attributionStrategy:
            pathCandidates.size > 0
              ? 'last-operation-owning-diagnostic-source'
              : 'last-compatible-map-operation',
          attributionCandidateOperationIds: orderedCandidates,
        },
      });
      continue;
    }
    attributed.push({
      ...diagnostic,
      details: { ...diagnostic.details, attributionStatus: 'no-owning-operation' },
    });
    attributed.push({
      code: 'MAP_VALIDATION_OPERATION_UNOWNED',
      severity: 'blocker',
      category: 'validation',
      message: `${diagnostic.code} cannot be attributed to any manifest operation`,
      ...(diagnostic.location === undefined ? {} : { location: diagnostic.location }),
      ...(diagnostic.related === undefined ? {} : { related: diagnostic.related }),
      details: {
        sourceDiagnosticCode: diagnostic.code,
        sourceDiagnosticFingerprint: fingerprint,
        attributionStatus: 'no-owning-operation',
      },
    });
  }
  return sortDiagnostics(attributed);
}

function normalizeSourceRoot(value: string): string {
  return value.replaceAll('\\', '/').replace(/^\.\//u, '').replace(/\/$/u, '');
}

function defaultMapPatterns(roots: { map: readonly string[] }): string[] {
  return roots.map.map((root) => `${normalizeSourceRoot(root)}/default.map`);
}

function sourceTextPatterns(roots: {
  map: readonly string[];
  states: readonly string[];
  localisation: readonly string[];
}): string[] {
  return [
    'common/bookmarks/**/*.txt',
    'common/terrain/*.txt',
    'common/buildings/*.txt',
    'descriptor.mod',
    WORLD_OUTPUT_MANIFEST,
    ...roots.map.flatMap((root) => {
      const normalized = normalizeSourceRoot(root);
      return ['map', 'csv', 'txt'].map((extension) => `${normalized}/**/*.${extension}`);
    }),
    ...roots.states.map((root) => `${normalizeSourceRoot(root)}/**/*.txt`),
    ...roots.localisation.flatMap((root) => {
      const normalized = normalizeSourceRoot(root);
      return [
        `${normalized}/english/**/*.{yml,yaml}`,
        `${normalized}/replace/**/*.{yml,yaml}`,
        `${normalized}/*.{yml,yaml}`,
      ];
    }),
  ];
}

const PROVINCE_BITMAP_SELECTORS = [
  ['provinces', 'provinces.bmp'],
  ['heightmap', 'heightmap.bmp'],
] as const;
// Border quality (opt-in) also reads the river and terrain bitmaps in the main snapshot.
const BORDER_BITMAP_SELECTORS = [
  ['provinces', 'provinces.bmp'],
  ['heightmap', 'heightmap.bmp'],
  ['rivers', 'rivers.bmp'],
  ['terrain', 'terrain.bmp'],
] as const;
const APPEARANCE_BITMAP_SELECTORS = [
  ['terrain', 'terrain.bmp'],
  ['rivers', 'rivers.bmp'],
  ['tree_definition', 'trees.bmp'],
] as const;

function provinceBitmapPatterns(
  defaultMaps: readonly ScannedFile[],
  mapRoots: readonly string[],
  selectors: ReadonlyArray<readonly [string, string]> = PROVINCE_BITMAP_SELECTORS,
): string[] {
  const activeByPath = new Map(
    defaultMaps
      .filter(({ shadowedBy }) => shadowedBy === undefined)
      .map((file) => [file.relativePath.replaceAll('\\', '/').toLowerCase(), file] as const),
  );
  // The province bitmap, and the heightmap that gives generated positions their height. Border
  // naturalness (opt-in) also reads the river and terrain bitmaps.
  const names = new Set<string>();
  for (const [selector, fallback] of selectors) {
    let activeName: string = fallback;
    for (const root of mapRoots) {
      const relativePath = `${normalizeSourceRoot(root)}/default.map`.toLowerCase();
      const active = activeByPath.get(relativePath);
      if (active === undefined) continue;
      activeName = defaultMapSelectorValue(active, selector, activeName);
      break;
    }
    names.add(activeName);
    for (const file of defaultMaps) names.add(defaultMapSelectorValue(file, selector, activeName));
  }
  const patterns = new Set<string>();
  for (const root of mapRoots) {
    const normalizedRoot = normalizeSourceRoot(root);
    for (const name of names) {
      const candidate = name.replaceAll('\\', '/');
      if (
        candidate.trim() === '' ||
        candidate.includes('\0') ||
        candidate.includes(':') ||
        path.posix.isAbsolute(candidate) ||
        path.win32.isAbsolute(name) ||
        candidate.split('/').includes('..')
      )
        continue;
      const normalizedName = path.posix.normalize(candidate).replace(/^\.\//u, '');
      if (normalizedName === '.' || normalizedName === '') continue;
      const selectedPath = path.posix.normalize(path.posix.join(normalizedRoot, normalizedName));
      if (selectedPath !== normalizedRoot && !selectedPath.startsWith(`${normalizedRoot}/`))
        continue;
      patterns.add(escapeFileGlob(selectedPath));
    }
  }
  return [...patterns].sort((left, right) => compareCodeUnits(left, right));
}

function mapSourceEvidence(snapshot: MapScanSnapshot): ReferenceSourceEvidence[] {
  if (snapshot.referenceSources === undefined) return snapshot.files;
  return [
    ...new Map(
      [...snapshot.files, ...(snapshot.referenceSources ?? [])].map((source) => [
        source.displayPath,
        source,
      ]),
    ).values(),
  ].sort(
    (left, right) =>
      left.loadOrder - right.loadOrder || compareCodeUnits(left.displayPath, right.displayPath),
  );
}

function sourceHashes(snapshot: MapScanSnapshot): Record<string, string> {
  return Object.fromEntries(
    mapSourceEvidence(snapshot).map(({ displayPath, sha256 }) => [displayPath, sha256]),
  );
}

function mapValidationEvidence(
  snapshot: MapScanSnapshot,
  validation: MapValidationResult,
): ArtifactWrite {
  const evidence = boundedSourceHashEvidence(sourceHashes(snapshot));
  const counts = diagnosticSeverityCounts(validation.diagnostics);
  const omissions = validation.diagnostics
    .filter((diagnostic) => diagnostic.code === 'MAP_DIAGNOSTICS_TRUNCATED')
    .map((diagnostic) => diagnostic.details ?? {});
  return {
    name: 'map-validation.json',
    mimeType: 'application/json',
    content: `${canonicalJson({ schemaVersion: 1, passed: validation.passed, checks: validation.checks, diagnosticCount: validation.diagnostics.length, counts, diagnostics: validation.diagnostics, omissionEvidence: omissions })}\n`,
    description: 'Complete bounded map validation diagnostics, counts and omission evidence',
    provenance: {
      kind: 'map-validation',
      toolVersion: PACKAGE_VERSION,
      schemaVersion: 'map-validation.v1',
      sourceHashes: evidence.sourceHashes,
      metadata: {
        sourceRevision: snapshot.revision,
        sourceHashInventory: evidence.inventory,
        diagnosticCount: validation.diagnostics.length,
      },
    },
  };
}

function mapBundleWithSourceHashes<T extends MapRenderBundle>(
  bundle: T,
  completeSourceHashes: Readonly<Record<string, string>>,
): T {
  const parsed = JSON.parse(bundle.json) as Record<string, unknown>;
  const json = `${canonicalJson({ ...parsed, sourceHashes: completeSourceHashes })}\n`;
  return {
    ...bundle,
    json,
    hashes: { ...bundle.hashes, json: sha256Bytes(json) },
  };
}

function validationWithPlan(
  validation: MapValidationResult,
  plan: MapOperationPlan,
): MapValidationResult {
  const diagnostics = sortDiagnostics([...plan.diagnostics, ...validation.diagnostics]);
  const choicesPassed = plan.blockers.length === 0;
  const checks = [
    {
      id: 'map-operation-choices',
      passed: choicesPassed,
      message: 'Every declarative map operation has complete, resolvable policies',
    },
    ...validation.checks,
  ];
  return {
    passed:
      choicesPassed &&
      validation.passed &&
      !diagnostics.some(({ severity }) => severity === 'error' || severity === 'blocker'),
    diagnostics,
    checks,
  };
}

/**
 * A map whose bitmap changed size (a new world) cannot be diffed pixel by pixel; its review
 * image is the whole proposed map, and every province counts as changed.
 */
async function wholeMapDiff(
  after: MapWorkspaceIndex,
  options: Parameters<typeof renderMapDiff>[2],
): Promise<Awaited<ReturnType<typeof renderMapDiff>>> {
  const rendered = await renderMap(after, {
    layer: 'state',
    overlays: ['coastlines', 'ports', 'victory-points', 'supply-nodes', 'railways'],
    positionRecords: 'counts',
    ...(options?.scale === undefined ? {} : { scale: options.scale }),
    ...(options?.signal === undefined ? {} : { signal: options.signal }),
    ...(options?.budget === undefined ? {} : { budget: options.budget }),
  });
  return {
    ...rendered,
    changedProvinceIds: after.definitions.map(({ id }) => id).filter((id) => id > 0),
    semantic: {
      definitions: [],
      stateMembership: [],
      regionMembership: [],
      states: [],
      ports: [],
      buildingPositions: [],
      unitPositions: [],
      weatherPositions: [],
      entityLocators: [],
      supplyNodes: [],
      railways: [],
      adjacencies: [],
      normalAdjacencies: [],
      supplyNodesChanged: true,
      railwaysChanged: true,
      adjacenciesChanged: true,
      normalAdjacenciesChanged: true,
    },
    ...(options?.review === undefined ? {} : { review: options.review }),
  };
}

export class AgentNudger {
  private readonly engine: CoreEngine;
  private readonly resolver: WorkspaceResolver;
  readonly scanner: WorkspaceScanner;
  readonly transactions: TransactionManager;
  readonly artifacts: ArtifactStore;

  public constructor(engine: CoreEngine);
  public constructor(
    resolver: WorkspaceResolver,
    transactions?: TransactionManager,
    artifacts?: ArtifactStore,
    scanner?: WorkspaceScanner,
  );
  public constructor(
    engineOrResolver: CoreEngine | WorkspaceResolver,
    transactions?: TransactionManager,
    artifacts = new ArtifactStore(),
    scanner = new WorkspaceScanner(),
  ) {
    this.engine =
      engineOrResolver instanceof CoreEngine
        ? engineOrResolver
        : new CoreEngine(engineOrResolver, {
            scanner,
            artifacts,
            ...(transactions === undefined ? {} : { transactions }),
          });
    this.resolver = this.engine.resolver;
    this.artifacts = this.engine.artifacts;
    this.scanner = this.engine.scanner;
    this.transactions = this.engine.transactions;
  }

  async scan(
    workspaceId: string,
    principal?: string,
    signal?: AbortSignal,
    includeExternalScriptReferences = false,
    includeWorldContext = false,
    includeAppearance = false,
    includeBorderInputs = false,
    includeContinentReferences = false,
    includeLandmass = false,
    includeCommonScripts = false,
  ): Promise<MapScanSnapshot> {
    const { files, sourceRoots } = await this.scanSources(
      workspaceId,
      principal,
      signal,
      includeExternalScriptReferences,
      includeWorldContext,
      includeAppearance,
      includeBorderInputs,
      includeContinentReferences,
      includeLandmass,
      includeCommonScripts,
    );
    const revision = hashCanonical(
      files.map(({ displayPath, loadOrder, sha256 }) => ({ displayPath, loadOrder, sha256 })),
    );
    return {
      workspaceId,
      revision,
      files,
      index: MapWorkspaceIndex.build(files, sourceRoots),
    };
  }

  /** The source files a map scan reads, without the index built from them. */
  private async scanSources(
    workspaceId: string,
    principal?: string,
    signal?: AbortSignal,
    includeExternalScriptReferences = false,
    includeWorldContext = false,
    includeAppearance = false,
    includeBorderInputs = false,
    includeContinentReferences = false,
    includeLandmass = false,
    includeCommonScripts = false,
  ) {
    signal?.throwIfAborted();
    const workspace = this.resolver.get(workspaceId, principal);
    const sourceRoots = {
      map: workspace.registration.roots.map,
      states: workspace.registration.roots.states,
      localisation: workspace.registration.roots.localisation,
    };
    const selectorSnapshot = await this.engine.scanFiles(
      workspaceId,
      { patterns: defaultMapPatterns(sourceRoots) },
      principal,
      signal,
    );
    const bitmapPatterns = provinceBitmapPatterns(
      selectorSnapshot.files,
      sourceRoots.map,
      includeAppearance || includeBorderInputs
        ? BORDER_BITMAP_SELECTORS
        : PROVINCE_BITMAP_SELECTORS,
    );
    const contentSnapshot = await this.engine.scanFiles(
      workspaceId,
      { patterns: [...sourceTextPatterns(sourceRoots), ...bitmapPatterns] },
      principal,
      signal,
    );
    const locatorSnapshot = await this.engine.scanFiles(
      workspaceId,
      { patterns: ['**/*.asset'], rootKinds: ['mod', 'fixture'] },
      principal,
      signal,
    );
    const externalScriptSnapshot = includeExternalScriptReferences
      ? await this.engine.scanFiles(
          workspaceId,
          {
            patterns: [...MAP_REFERENCE_SCRIPT_PATTERNS],
          },
          principal,
          signal,
        )
      : undefined;
    const worldContextSnapshot = includeWorldContext
      ? await this.engine.scanFiles(
          workspaceId,
          {
            patterns: [
              'common/state_category/**/*.txt',
              'common/country_tags/*.txt',
              ...sourceRoots.map.flatMap((root) =>
                ['terrain', 'rivers', 'trees', 'cities'].map((name) => `${root}/${name}.bmp`),
              ),
            ],
          },
          principal,
          signal,
        )
      : undefined;
    const generatedOutputsSnapshot = includeWorldContext
      ? await this.engine.scanFiles(
          workspaceId,
          {
            rootKinds: ['mod'],
            patterns: [
              'common/countries/*.txt',
              'common/country_tags/*.txt',
              'history/countries/*.txt',
              'history/units/*.txt',
              'common/on_actions/world.txt',
              'common/ai_areas/world.txt',
              'common/ai_strategy_plans/world.txt',
              'gfx/flags/**/*.tga',
              ...sourceRoots.map.flatMap((root) => [`${root}/**/*.bmp`, `${root}/terrain/*.dds`]),
            ],
          },
          principal,
          signal,
        )
      : undefined;
    // Appearance validation reads the bitmaps and colour maps the mod itself ships.
    const appearanceSnapshot = includeAppearance
      ? await this.engine.scanFiles(
          workspaceId,
          {
            rootKinds: ['mod', 'fixture'],
            patterns: [
              ...provinceBitmapPatterns(
                selectorSnapshot.files,
                sourceRoots.map,
                APPEARANCE_BITMAP_SELECTORS,
              ),
              ...sourceRoots.map.flatMap((root) => {
                const normalized = normalizeSourceRoot(root);
                return [
                  `${normalized}/cities.bmp`,
                  `${normalized}/world_normal.bmp`,
                  `${normalized}/terrain/colormap_*.dds`,
                ];
              }),
            ],
          },
          principal,
          signal,
        )
      : undefined;
    // add_landmass edits every raster of the map from whichever root holds it (the base game's
    // included) and checks owners and state categories against the mod's definitions.
    const landmassSnapshot = includeLandmass
      ? await this.engine.scanFiles(
          workspaceId,
          {
            patterns: [
              'common/state_category/**/*.txt',
              'common/country_tags/*.txt',
              ...sourceRoots.map.flatMap((root) => {
                const normalized = normalizeSourceRoot(root);
                return [
                  ...['heightmap', 'terrain', 'rivers', 'trees', 'cities', 'world_normal'].map(
                    (name) => `${normalized}/${name}.bmp`,
                  ),
                  `${normalized}/terrain/colormap_rgb_cityemissivemask_a.dds`,
                  `${normalized}/terrain/colormap_water_*.dds`,
                ];
              }),
            ],
          },
          principal,
          signal,
        )
      : undefined;
    // Every common/ script, read when an island may absorb a sea province: any of them may name it.
    const commonScriptSnapshot = includeCommonScripts
      ? await this.engine.scanFiles(
          workspaceId,
          { patterns: ['common/**/*.txt'] },
          principal,
          signal,
        )
      : undefined;
    // Scripts that may name a continent, read when a new world drops the inherited continents.
    const continentSnapshot = includeContinentReferences
      ? await this.engine.scanFiles(
          workspaceId,
          { patterns: [...CONTINENT_REFERENCE_SCRIPT_PATTERNS] },
          principal,
          signal,
        )
      : undefined;
    signal?.throwIfAborted();
    const collected = [
      ...contentSnapshot.files,
      ...locatorSnapshot.files,
      ...(externalScriptSnapshot?.files ?? []),
      ...(worldContextSnapshot?.files ?? []).filter(
        (file) =>
          !contentSnapshot.files.some((existing) => existing.displayPath === file.displayPath),
      ),
      ...(appearanceSnapshot?.files ?? []).filter(
        (file) =>
          ![...contentSnapshot.files, ...(worldContextSnapshot?.files ?? [])].some(
            (existing) => existing.displayPath === file.displayPath,
          ),
      ),
      ...(generatedOutputsSnapshot?.files ?? []).filter(
        (file) =>
          ![...contentSnapshot.files, ...(worldContextSnapshot?.files ?? [])].some(
            (existing) => existing.displayPath === file.displayPath,
          ),
      ),
    ];
    for (const file of [...(landmassSnapshot?.files ?? []), ...(commonScriptSnapshot?.files ?? [])])
      if (!collected.some((existing) => existing.displayPath === file.displayPath))
        collected.push(file);
    const collectedPaths = new Set(collected.map(({ displayPath }) => displayPath));
    const files = [
      ...collected,
      ...(continentSnapshot?.files ?? []).filter((file) => !collectedPaths.has(file.displayPath)),
    ].sort(
      (left, right) =>
        left.loadOrder - right.loadOrder || compareCodeUnits(left.displayPath, right.displayPath),
    );
    return { files, sourceRoots };
  }

  /**
   * The post-write validation of a map write. A write whose plan accepted pre-existing findings
   * under a stated baseline (ADR 0090) accepts the same findings after it: the plan's complete
   * validation report names them, and the written map is validated with the same detail ceiling.
   * Every other finding, and every finding of a write without an accepted baseline, is judged as
   * before. A report that cannot be read accepts nothing (issue 357).
   */
  async validateWritten(
    workspaceId: string,
    planned: { diagnostics: readonly Diagnostic[]; artifacts: readonly ArtifactLink[] },
    principal?: string,
    signal?: AbortSignal,
  ): Promise<{ validation: MapValidationResult; accepted: number }> {
    const acceptedInPlan = planned.diagnostics.some(
      ({ details }) => details?.attributionStatus === 'accepted-baseline',
    );
    const report = planned.artifacts.find(
      ({ name }) =>
        name === 'map-validation.json' ||
        (name.startsWith('map-validation.json.') && name.endsWith('.chunks.json')),
    );
    let accepted: Set<string> | undefined;
    if (acceptedInPlan && report !== undefined) {
      try {
        const read = await this.artifacts.readLogical(
          this.resolver.get(workspaceId, principal),
          report.uri,
          { mimeType: 'application/json', maxBytes: 268_435_456, maxChunks: 65_536 },
          signal,
        );
        const parsed = JSON.parse(read.bytes.toString('utf8')) as { diagnostics?: unknown };
        if (Array.isArray(parsed.diagnostics))
          accepted = new Set(
            (parsed.diagnostics as Diagnostic[])
              .filter(({ details }) => details?.attributionStatus === 'accepted-baseline')
              .map(diagnosticFingerprint),
          );
      } catch (error) {
        if (signal?.aborted === true) throw error;
        accepted = undefined;
      }
    }
    if (accepted === undefined || accepted.size === 0)
      return {
        validation: (await this.validate(workspaceId, principal, signal)).validation,
        accepted: 0,
      };
    const snapshot = await this.scan(workspaceId, principal, signal);
    const raw = await validateMapAsync(snapshot.index, {
      diagnosticLimit: MAP_BASELINE_DIAGNOSTIC_LIMIT,
      ...(signal === undefined ? {} : { signal }),
    });
    let count = 0;
    const diagnostics = raw.diagnostics.map((diagnostic): Diagnostic => {
      if (
        (diagnostic.severity !== 'error' && diagnostic.severity !== 'blocker') ||
        !accepted.has(diagnosticFingerprint(diagnostic))
      )
        return diagnostic;
      count += 1;
      return {
        ...diagnostic,
        severity: 'warning',
        details: {
          ...diagnostic.details,
          attributionStatus: 'accepted-baseline',
          baselineSeverity: diagnostic.severity,
        },
      };
    });
    const checks = mapValidationChecks(diagnostics);
    return {
      validation: {
        diagnostics,
        checks,
        passed:
          checks.every(({ passed }) => passed) &&
          !diagnostics.some(({ severity }) => severity === 'error' || severity === 'blocker'),
      },
      accepted: count,
    };
  }

  async validate(
    workspaceId: string,
    principal?: string,
    signal?: AbortSignal,
    scripts = false,
    includeAppearance = false,
  ): Promise<{
    snapshot: MapScanSnapshot;
    validation: MapValidationResult;
    scriptReferences?: { references: number; missing: number };
  }> {
    const snapshot = await this.scan(
      workspaceId,
      principal,
      signal,
      scripts,
      false,
      includeAppearance,
    );
    const validation = await validateMapAsync(
      snapshot.index,
      signal === undefined ? {} : { signal },
    );
    if (!scripts) return { snapshot, validation };
    const consistency = mapScriptConsistency(snapshot.index);
    const diagnostics = sortDiagnostics([...validation.diagnostics, ...consistency.diagnostics]);
    return {
      snapshot,
      validation: {
        ...validation,
        passed:
          validation.passed &&
          !consistency.diagnostics.some(({ severity }) => severity === 'error'),
        diagnostics,
        checks: [
          ...validation.checks,
          {
            id: 'map-script-references',
            passed: consistency.missing === 0,
            message: `${consistency.references} script reference(s) to map entities checked; ${consistency.missing} name an undefined state, province or region`,
          },
        ],
      },
      scriptReferences: { references: consistency.references, missing: consistency.missing },
    };
  }

  private async prepareOperations(
    workspaceId: string,
    operations: readonly MapOperation[],
    principal?: string,
    signal?: AbortSignal,
    synthesisCheck = false,
    baselineOptions: MapBaselineOptions = {},
  ): Promise<PreparedMapOperations> {
    signal?.throwIfAborted();
    const stated = baselineOptions.baselineFingerprint;
    // The host's own fingerprint of the current source is the evidence; the stated one only opts in.
    const current =
      stated === undefined
        ? undefined
        : await this.baselineFingerprint(workspaceId, principal, signal);
    const snapshot = await this.scan(
      workspaceId,
      principal,
      signal,
      operations.some(
        (operation) =>
          operation.kind === 'renumber_map_entity' ||
          operation.kind === 'remap_map_references' ||
          'remapReferences' in operation ||
          // An absorbed sea province must not be named by fleets, events or other scripts.
          (operation.kind === 'add_landmass' && operation.absorbCoveredSeaProvinces === true),
      ),
      // record_world_outputs needs every world output scanned, as create_world does.
      operations.some(
        (operation) =>
          operation.kind === 'create_world' || operation.kind === 'record_world_outputs',
      ),
      false,
      operations.some(
        (operation) =>
          operation.kind === 'assign_territory' || operation.kind === 'repartition_states',
      ),
      operations.some(
        (operation) =>
          operation.kind === 'create_world' && operation.inheritedContinents === 'drop',
      ),
      operations.some((operation) => operation.kind === 'add_landmass'),
      operations.some(
        (operation) =>
          operation.kind === 'add_landmass' && operation.absorbCoveredSeaProvinces === true,
      ),
    );
    const referenceWorlds = new Map<string, PreparedReferenceWorld>();
    const referenceImages: PreparedMapOperations['referenceImages'] = [];
    const referenceLoads = new Map<string, LoadedReferenceWorld>();
    for (const operation of operations) {
      if (operation.kind !== 'create_world' || operation.reference === undefined) continue;
      const loaded = await prepareReferenceWorld(
        this.resolver,
        workspaceId,
        operation,
        principal,
        signal,
      );
      referenceWorlds.set(operation.id, loaded.prepared);
      referenceImages.push({
        operationId: operation.id,
        // A registered drawing is shown as it lies in the world frame, not as drawn.
        bytes: loaded.previewBytes ?? loaded.images[0]!.bytes,
        source: loaded.images[0]!.source,
      });
      referenceLoads.set(operation.id, loaded);
      for (const evidence of [...loaded.images.map(({ source }) => source), ...loaded.documents]) {
        snapshot.referenceSources ??= [];
        const previous = snapshot.referenceSources.findIndex(
          (file) => file.displayPath === evidence.displayPath,
        );
        if (previous < 0) snapshot.referenceSources.push(evidence);
        else snapshot.referenceSources[previous] = evidence;
      }
    }
    const geographyModels = new Map<string, PreparedGeography>();
    for (const operation of operations) {
      const landmass = operation.kind === 'add_landmass';
      if ((operation.kind !== 'create_world' && !landmass) || !operationHasGeography(operation))
        continue;
      // An island's geography uses the frame of the map it is added to.
      const bitmap = snapshot.index.provinceBitmap;
      if (landmass && bitmap === undefined)
        throw new ServiceError(
          'MAP_LANDMASS_SOURCE_UNSAFE',
          'The map has no readable provinces.bmp, so an island cannot be placed on it',
        );
      const geography = await prepareGeography(
        this.resolver,
        workspaceId,
        landmass
          ? {
              id: operation.id,
              width: bitmap!.width,
              height: bitmap!.height,
              geography: operation.geography,
              geographyPath: operation.geographyPath,
              // A drawn mask supplies the island's coast, so the model declares no land.
              ...(operation.maskImage === undefined ? {} : { reference: operation.maskImage }),
            }
          : operation,
        principal,
        signal,
      );
      geographyModels.set(operation.id, geography);
      if (geography.source.kind === 'file') {
        const evidence = geography.source.evidence;
        snapshot.referenceSources ??= [];
        const previous = snapshot.referenceSources.findIndex(
          (file) => file.displayPath === evidence.displayPath,
        );
        if (previous < 0) snapshot.referenceSources.push(evidence);
        else snapshot.referenceSources[previous] = evidence;
      }
    }
    // An imported reference reports what it supplied and how far the model agrees with it.
    const imports: PreparedImport[] = [];
    const importDiagnostics: Diagnostic[] = [];
    for (const operation of operations) {
      if (operation.kind !== 'create_world') continue;
      const loaded = referenceLoads.get(operation.id);
      if (loaded === undefined) continue;
      const built = importEvidence(operation, loaded, geographyModels.get(operation.id));
      if (built === undefined) continue;
      imports.push(built.prepared);
      importDiagnostics.push(...built.diagnostics);
    }
    snapshot.files.sort(
      (left, right) =>
        left.loadOrder - right.loadOrder || compareCodeUnits(left.displayPath, right.displayPath),
    );
    snapshot.revision = hashCanonical(
      mapSourceEvidence(snapshot).map(({ displayPath, loadOrder, sha256 }) => ({
        displayPath,
        loadOrder,
        sha256,
      })),
    );
    const landmassMasks = new Map<string, PreparedLandmassMask>();
    for (const operation of operations) {
      if (operation.kind !== 'add_landmass' || operation.maskImage === undefined) continue;
      const mask = await readLandmassMask(
        this.resolver,
        workspaceId,
        operation.maskImage.path,
        principal,
        signal,
      );
      landmassMasks.set(operation.id, mask.prepared);
      snapshot.referenceSources ??= [];
      snapshot.referenceSources.push(mask.evidence);
    }
    const supportedVersion = await gameSupportedVersion(
      this.resolver.get(workspaceId, principal).gameRoot,
    );
    const plan = await planMapOperationsAsync(snapshot.index, operations, signal, {
      ...(supportedVersion === undefined ? {} : { supportedVersion }),
      referenceWorlds,
      geographyModels,
      landmassMasks,
      ...(synthesisCheck ? { synthesisCheck: true } : {}),
    });
    // Model diagnostics (including warnings of a model that is otherwise usable) travel with the plan.
    for (const geography of geographyModels.values())
      plan.diagnostics.push(...geography.diagnostics);
    // Border naturalness of what would be written, for the operations that ask for it.
    const territoryQuality = await evaluateTerritoryQuality(plan, signal);
    if (territoryQuality !== undefined) {
      plan.diagnostics.push(...territoryQuality.diagnostics);
      plan.blockers.push(...territoryQuality.blockers);
      for (const report of plan.territory ?? []) {
        const found = territoryQuality.operations.find(
          ({ operationId }) => operationId === report.operationId,
        );
        if (found !== undefined)
          report.borderQuality.verdicts = found.layers.map(
            ({ layer, report: measured, check }) => ({
              layer,
              status: measured.status,
              enrichment: measured.barrier.enrichment,
              naturalShare: measured.natural.share,
              straightFraction: measured.straightness.fraction,
              passed: check.passed,
            }),
          );
      }
    }
    plan.diagnostics.push(...importDiagnostics);
    const newWorld = operations.some(({ kind }) => kind === 'create_world');
    const baselineReport: MapStatedBaselineReport | undefined =
      stated === undefined
        ? undefined
        : { stated, matched: stated === current, accepted: 0, insideFootprint: 0 };
    if (baselineReport !== undefined && !baselineReport.matched)
      plan.diagnostics.push({
        code: 'MAP_BASELINE_STALE',
        severity: 'blocker',
        category: 'validation',
        message:
          'The stated baseline fingerprint does not match the current map source; validate the untouched map again and state its new fingerprint',
        details: { statedBaselineFingerprint: stated },
      });
    if (baselineReport?.matched === true && newWorld)
      plan.diagnostics.push({
        code: 'MAP_BASELINE_NOT_APPLICABLE',
        severity: 'blocker',
        category: 'validation',
        message:
          'A stated baseline cannot apply to create_world: a new world replaces the whole map and has no baseline (ADR 0070)',
      });
    // With a matched baseline both validations keep every finding, so none hides behind the cut.
    const acceptBaseline = baselineReport?.matched === true && !newWorld;
    const limit = acceptBaseline ? { diagnosticLimit: MAP_BASELINE_DIAGNOSTIC_LIMIT } : {};
    // A new world replaces the whole map: findings of the map it replaces are not its baseline,
    // so every finding of the generated map is judged on its own and belongs to the world
    // operation (ADR 0070).
    const baselineValidation = newWorld
      ? { passed: true, diagnostics: [], checks: [] }
      : await validateMapAsync(snapshot.index, {
          ...limit,
          // A write copies inherited map files (the base game's definition.csv, unitstacks.txt)
          // into the mod, and the validation after it reports their findings at mod paths. The
          // stated baseline must hold those findings too, or the base game's own errors count as
          // new ones of the write (issue 357).
          ...(acceptBaseline ? { includeBaselineDiagnostics: true } : {}),
          ...(signal === undefined ? {} : { signal }),
        });
    // A new world has nothing to compare its bitmap format and pixels with.
    const worldOperation = operations.find((operation) => operation.kind === 'create_world');
    // A world that failed to generate left the workspace map unchanged; validating that map would
    // report only its old findings, so the generation blocker stands alone.
    const worldFailed =
      worldOperation !== undefined &&
      (plan.blockers.some(({ operationId }) => operationId === worldOperation.id) ||
        synthesisCheck);
    const rawValidation: MapValidationResult = worldFailed
      ? { passed: true, diagnostics: [], checks: [] }
      : await validateMapAsync(plan.finalIndex, {
          ...limit,
          ...(newWorld ? {} : { baseline: snapshot.index }),
          ...(worldOperation?.kind === 'create_world' && worldOperation.edge !== undefined
            ? { edgeMode: worldOperation.edge.mode ?? 'sea-band' }
            : {}),
          ...(signal === undefined ? {} : { signal }),
          ...(plan.expectedChangedBounds === undefined
            ? {}
            : { expectedChangedBounds: plan.expectedChangedBounds }),
        });
    const footprint = acceptBaseline
      ? mapWriteFootprint(
          snapshot.index,
          plan.finalIndex,
          // Written paths, normalized as attribution matches them (`ownersByPath`).
          new Set(
            plan.changes.map(({ relativePath }) =>
              relativePath.replaceAll('\\', '/').toLowerCase(),
            ),
          ),
          normalizedDiagnosticPath,
        )
      : undefined;
    const attributedValidation: MapValidationResult = {
      ...rawValidation,
      diagnostics: attributeMapValidationDiagnostics({
        diagnostics: rawValidation.diagnostics,
        operations: plan.operations,
        changes: plan.changes,
        baselineDiagnostics: baselineValidation.diagnostics,
        ...(footprint === undefined ? {} : { acceptedBaseline: footprint }),
      }),
    };
    if (footprint !== undefined) {
      // Accepted pre-existing errors no longer fail their family's check; everything else still does.
      attributedValidation.checks = mapValidationChecks(attributedValidation.diagnostics);
      attributedValidation.passed =
        attributedValidation.checks.every(({ passed }) => passed) &&
        !attributedValidation.diagnostics.some(
          ({ severity }) => severity === 'error' || severity === 'blocker',
        );
    }
    if (baselineReport !== undefined)
      for (const diagnostic of attributedValidation.diagnostics) {
        const status = diagnostic.details?.attributionStatus;
        if (status === 'accepted-baseline') baselineReport.accepted += 1;
        else if (
          acceptBaseline &&
          status === 'pre-existing-baseline' &&
          diagnostic.code !== 'MAP_VALIDATION_OPERATION_UNOWNED'
        )
          baselineReport.insideFootprint += 1;
      }
    return {
      snapshot,
      plan,
      validation: validationWithPlan(attributedValidation, plan),
      referenceImages,
      geography: [...geographyModels.values()],
      territory: { reports: plan.territory ?? [], quality: territoryQuality },
      imports,
      ...(baselineReport === undefined ? {} : { baseline: baselineReport }),
    };
  }

  /**
   * The baseline fingerprint of a workspace's current map source (ADR 0090), over the same scan
   * whatever tool asks: a full validation reports it, and a write that states it is checked
   * against it.
   */
  async baselineFingerprint(
    workspaceId: string,
    principal?: string,
    signal?: AbortSignal,
  ): Promise<string> {
    // The files of a base scan, hashed without building the map index from them (issue 272).
    const { files } = await this.scanSources(workspaceId, principal, signal);
    return mapBaselineFingerprint(files);
  }

  async plan(input: MapPlanInput): Promise<MapPlanResult & { baseline?: MapStatedBaselineReport }> {
    const prepared = await this.prepareOperations(
      input.workspaceId,
      input.operations,
      input.principal,
      input.signal,
      false,
      input.baselineFingerprint === undefined
        ? {}
        : { baselineFingerprint: input.baselineFingerprint },
    );
    const planned = await this.planPrepared(input, prepared);
    return prepared.baseline === undefined ? planned : { ...planned, baseline: prepared.baseline };
  }

  /** Plans the transaction; a limit hit on pre-existing findings names the stated baseline. */
  private async planTransaction(
    prepared: PreparedMapOperations,
    input: Parameters<TransactionManager['plan']>[0],
  ): Promise<TransactionManifest> {
    try {
      return await this.transactions.plan(input);
    } catch (error) {
      throw withBaselineRemedy(error, prepared);
    }
  }

  private async planPrepared(
    input: MapPlanInput,
    prepared: PreparedMapOperations,
  ): Promise<MapPlanResult> {
    input.signal?.throwIfAborted();
    const { snapshot, plan, validation } = prepared;
    if (snapshot.workspaceId !== input.workspaceId) {
      throw new ServiceError(
        'MAP_PREPARED_WORKSPACE_MISMATCH',
        'Prepared map operations belong to another workspace',
      );
    }
    const reportWrite = mapValidationEvidence(snapshot, validation);
    const existingReport = input.artifacts?.find(
      ({ name }) =>
        name === reportWrite.name ||
        (name.startsWith(`${reportWrite.name}.`) && name.endsWith('.chunks.json')),
    );
    const report =
      existingReport ??
      publicArtifactLink(
        await this.artifacts.putChunked(
          this.resolver.get(input.workspaceId, input.principal),
          reportWrite.name,
          reportWrite.mimeType,
          reportWrite.content,
          reportWrite.provenance,
          reportWrite.description,
          input.signal,
        ),
      );
    const journalDiagnostics = rollupRepeatedSoftDiagnostics(validation.diagnostics, report);
    const artifacts = [
      ...(input.artifacts ?? []),
      ...(existingReport === undefined ? [report] : []),
    ];
    const transaction = await this.planTransaction(prepared, {
      workspaceId: input.workspaceId,
      ...(input.principal === undefined ? {} : { principal: input.principal }),
      operationKind: 'agent-nudger-map-changes',
      operations: plan.operations,
      changes: plan.changes,
      readDependencies: readDependenciesFromScannedFiles(mapSourceEvidence(snapshot)),
      artifacts,
      validate: (proposed, signal) => {
        signal?.throwIfAborted();
        const expected = new Map(
          plan.changes.map((change) => [change.relativePath, change.content]),
        );
        const current = new Map(
          snapshot.files
            .filter(({ rootKind, shadowedBy }) => rootKind === 'mod' && shadowedBy === undefined)
            .map(({ relativePath, bytes }) => [relativePath, bytes] as const),
        );
        const exactProposedBytes =
          proposed.size <= expected.size &&
          [...expected].every(([relativePath, planned]) => {
            const content = proposed.has(relativePath)
              ? proposed.get(relativePath)
              : (current.get(relativePath) ?? null);
            if (content === undefined) return false;
            if (content === null || planned === null) return content === planned;
            return Buffer.from(content).equals(Buffer.from(planned));
          }) &&
          [...proposed.keys()].every((relativePath) => expected.has(relativePath));
        const diagnostics = exactProposedBytes
          ? journalDiagnostics
          : [
              ...journalDiagnostics,
              {
                code: 'MAP_TRANSACTION_BYTES_MISMATCH',
                severity: 'blocker' as const,
                category: 'validation' as const,
                message: 'Transaction dry-run bytes differ from the validated map operation plan',
              },
            ];
        return Promise.resolve({
          diagnostics,
          checks: [
            {
              id: 'map-proposed-bytes-match',
              passed: exactProposedBytes,
              message: exactProposedBytes
                ? 'Transaction bytes exactly match the validated in-memory map plan'
                : 'Transaction bytes differ from the validated in-memory map plan',
            },
            ...validation.checks,
          ],
        });
      },
      ...(input.signal === undefined ? {} : { signal: input.signal }),
    });
    return { transaction, plan, validation };
  }

  /** The look of a box with the files of a plan in place, before anything is written. */
  async renderPlannedLook(
    workspaceId: string,
    plan: Pick<MapOperationPlan, 'changes' | 'finalIndex'>,
    options: MapRenderOptions & { principal?: string; signal?: AbortSignal },
  ): Promise<Buffer> {
    const key = (relativePath: string): string => relativePath.replaceAll('\\', '/').toLowerCase();
    const directory = await mkdtemp(path.join(tmpdir(), 'hoi4-map-look-'));
    try {
      const planned = new Map<string, string>();
      for (const [ordinal, { relativePath, content }] of plan.changes.entries()) {
        if (content === null || !/\.(?:bmp|dds)$/iu.test(relativePath)) continue;
        const target = path.join(directory, `${ordinal}${path.extname(relativePath)}`);
        await writeFile(target, content);
        planned.set(key(relativePath), target);
      }
      const { png } = await renderLook({
        index: plan.finalIndex,
        options: { ...options, layer: 'look' },
        mapRoots: this.resolver.get(workspaceId, options.principal).registration.roots.map,
        scan: async (patterns) =>
          (
            await this.engine.scanFiles(
              workspaceId,
              { patterns },
              options.principal,
              options.signal,
            )
          ).files.map((file) => {
            const absolutePath = planned.get(key(file.relativePath));
            return absolutePath === undefined ? file : { ...file, absolutePath };
          }),
      });
      return png;
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  }

  async renderAndStore(
    workspaceId: string,
    options: MapRenderOptions & { principal?: string; signal?: AbortSignal } = {},
  ): Promise<StoredMapRender> {
    const snapshot = await this.scan(
      workspaceId,
      options.principal,
      options.signal,
      false,
      false,
      options.overlays?.includes('border-quality') === true,
    );
    const lookBundle =
      options.layer === 'look'
        ? await renderLook({
            index: snapshot.index,
            options,
            mapRoots: this.resolver.get(workspaceId, options.principal).registration.roots.map,
            scan: async (patterns) =>
              (
                await this.engine.scanFiles(
                  workspaceId,
                  { patterns },
                  options.principal,
                  options.signal,
                )
              ).files,
          })
        : undefined;
    const rawBundle =
      lookBundle ??
      (await renderMap(snapshot.index, {
        ...options,
        budget: options.budget ?? new RenderBudget(),
      }));
    const completeSourceHashes = sourceHashes(snapshot);
    const sourceEvidence = boundedSourceHashEvidence(completeSourceHashes);
    const bundle = mapBundleWithSourceHashes(rawBundle, completeSourceHashes);
    const workspace = this.resolver.get(workspaceId, options.principal);
    const layer = options.layer ?? 'province';
    const tileSuffix =
      options.tile === undefined && options.area === undefined
        ? ''
        : `-tile-${hashCanonical({ tile: bundle.tile, area: options.area, overlays: [...new Set(options.overlays ?? [])].sort(), scale: options.scale ?? 1, look: options.look }).slice(0, 12)}`;
    const provenance = {
      kind: 'map-render',
      toolVersion: PACKAGE_VERSION,
      schemaVersion: 'map-render.v1',
      sourceHashes: sourceEvidence.sourceHashes,
      renderProfile: {
        offline: true,
        layer,
        overlays: [...new Set(options.overlays ?? [])].sort(),
        scale: options.scale ?? 1,
        ...(bundle.tile === undefined ? {} : { tile: bundle.tile }),
        ...(options.area === undefined ? {} : { area: options.area }),
        ...(lookBundle === undefined ? {} : { look: lookBundle.look }),
      },
      metadata: { sourceHashInventory: sourceEvidence.inventory },
    };
    const writes: ArtifactWrite[] = [
      {
        name: `map-${layer}${tileSuffix}.png`,
        mimeType: 'image/png',
        content: bundle.png,
        provenance,
      },
      {
        name: `map-${layer}${tileSuffix}.json`,
        mimeType: 'application/json',
        content: bundle.json,
        provenance,
      },
      // The look render is one picture and its record, with no clickable navigator.
      ...(lookBundle === undefined
        ? [
            {
              name: `map-${layer}${tileSuffix}.html`,
              mimeType: 'text/html',
              content: bundle.html,
              provenance,
            },
          ]
        : []),
    ];
    const artifacts = await this.artifacts.withAtomicChunkedWrites(
      workspace,
      writes,
      (stored) => Promise.resolve([...stored]),
      options.signal,
    );
    return {
      bundle,
      ...(lookBundle === undefined ? {} : { look: lookBundle.look }),
      artifacts,
      revision: snapshot.revision,
      filesScanned: mapSourceEvidence(snapshot).map(({ displayPath }) => displayPath),
    };
  }

  async renderDiffAndStore(
    workspaceId: string,
    operations: readonly MapOperation[],
    options: Pick<MapRenderOptions, 'scale'> & { principal?: string; signal?: AbortSignal } = {},
  ): Promise<StoredMapDiff> {
    const prepared = await this.prepareOperations(
      workspaceId,
      operations,
      options.principal,
      options.signal,
    );
    return this.renderPreparedDiffAndStore(prepared, operations, options);
  }

  /**
   * Build review evidence and a hash-bound transaction from one immutable scan and operation plan.
   * Any source edit after this preparation is rejected by the transaction read-dependency checks.
   */
  async planRewriteWithDiff(input: MapRewritePlanInput): Promise<MapRewritePlanResult> {
    const prepared = await this.prepareOperations(
      input.workspaceId,
      input.operations,
      input.principal,
      input.signal,
      false,
      input.baselineFingerprint === undefined
        ? {}
        : { baselineFingerprint: input.baselineFingerprint },
    );
    const diff = await this.renderPreparedDiffAndStore(prepared, input.operations, {
      ...(input.diffScale === undefined ? {} : { scale: input.diffScale }),
      ...(input.principal === undefined ? {} : { principal: input.principal }),
      ...(input.signal === undefined ? {} : { signal: input.signal }),
    });
    const planned = await this.planPrepared(
      {
        workspaceId: input.workspaceId,
        operations: input.operations,
        artifacts: diff.artifacts.map(publicArtifactLink),
        ...(input.principal === undefined ? {} : { principal: input.principal }),
        ...(input.signal === undefined ? {} : { signal: input.signal }),
      },
      prepared,
    );
    return {
      ...diff,
      ...planned,
      ...(prepared.baseline === undefined ? {} : { baseline: prepared.baseline }),
    };
  }

  /**
   * Run the relief and river synthesis of every `create_world` with `synthesisCheck` and report
   * the model's rivers that cannot reach their mouths, without generating or writing anything.
   */
  async checkSynthesis(input: MapPlanInput): Promise<{
    plan: MapOperationPlan;
    geography: PreparedGeography[];
    diagnostics: Diagnostic[];
    artifacts: StoredArtifact[];
    filesScanned: string[];
  }> {
    const prepared = await this.prepareOperations(
      input.workspaceId,
      input.operations,
      input.principal,
      input.signal,
      true,
    );
    const writes = await this.geographyArtifacts(prepared, input.signal, new RenderBudget());
    const artifacts = await this.artifacts.withAtomicChunkedWrites(
      this.resolver.get(input.workspaceId, input.principal),
      writes,
      (stored) => Promise.resolve([...stored]),
      input.signal,
    );
    return {
      plan: prepared.plan,
      geography: prepared.geography,
      diagnostics: sortDiagnostics([
        ...prepared.plan.diagnostics,
        ...prepared.geography.flatMap(({ diagnostics }) => diagnostics),
      ]),
      artifacts,
      filesScanned: mapSourceEvidence(prepared.snapshot).map(({ displayPath }) => displayPath),
    };
  }

  /** Build validated offline evidence without planning or applying a write transaction. */
  async previewRewriteWithDiff(input: MapRewritePlanInput): Promise<
    StoredMapDiff & {
      validation: MapValidationResult;
      diagnostics: Diagnostic[];
      baseline?: MapStatedBaselineReport;
    }
  > {
    const prepared = await this.prepareOperations(
      input.workspaceId,
      input.operations,
      input.principal,
      input.signal,
      false,
      input.baselineFingerprint === undefined
        ? {}
        : { baselineFingerprint: input.baselineFingerprint },
    );
    const diff = await this.renderPreparedDiffAndStore(prepared, input.operations, {
      ...(input.diffScale === undefined ? {} : { scale: input.diffScale }),
      ...(input.principal === undefined ? {} : { principal: input.principal }),
      ...(input.signal === undefined ? {} : { signal: input.signal }),
    });
    return {
      ...diff,
      validation: prepared.validation,
      ...(prepared.baseline === undefined ? {} : { baseline: prepared.baseline }),
      diagnostics: rollupRepeatedSoftDiagnostics(
        prepared.validation.diagnostics,
        publicArtifactLink(
          diff.artifacts.find(
            (artifact) =>
              artifact.name === 'map-validation.json' ||
              (artifact.name.startsWith('map-validation.json.') &&
                artifact.name.endsWith('.chunks.json')),
          )!,
        ),
      ),
    };
  }

  private async geographyArtifacts(
    prepared: Pick<PreparedMapOperations, 'geography'>,
    signal?: AbortSignal,
    budget?: RenderBudget,
  ): Promise<ArtifactWrite[]> {
    const writes: ArtifactWrite[] = [];
    for (const [ordinal, geography] of prepared.geography.entries())
      writes.push(
        ...(await buildGeographyArtifacts({
          prepared: geography,
          ordinal,
          sourceHashes:
            geography.source.kind === 'file'
              ? { [geography.source.evidence.displayPath]: geography.source.sha256 }
              : { 'inline:geography': geography.source.sha256 },
          ...(budget === undefined ? {} : { budget }),
          ...(signal === undefined ? {} : { signal }),
        })),
      );
    return writes;
  }

  /**
   * Validate and draw the geography model of every `create_world` operation without scanning or
   * planning the map: the review step before any synthesis. Nothing in the mod changes.
   */
  async previewGeographyModels(input: {
    workspaceId: string;
    operations: readonly MapOperation[];
    principal?: string;
    signal?: AbortSignal;
  }): Promise<{
    geography: PreparedGeography[];
    imports: ImportReport[];
    importDiagnostics: Diagnostic[];
    artifacts: StoredArtifact[];
    filesScanned: string[];
  }> {
    input.signal?.throwIfAborted();
    const geography: PreparedGeography[] = [];
    const imports: PreparedImport[] = [];
    const importDiagnostics: Diagnostic[] = [];
    const referenceFiles: string[] = [];
    for (const operation of input.operations) {
      if (operation.kind !== 'create_world' || !operationHasGeography(operation)) continue;
      const prepared = await prepareGeography(
        this.resolver,
        input.workspaceId,
        operation,
        input.principal,
        input.signal,
      );
      geography.push(prepared);
      // The drawing beside the model is registered and compared too, without planning a map.
      if (operation.reference === undefined) continue;
      const loaded = await prepareReferenceWorld(
        this.resolver,
        input.workspaceId,
        operation,
        input.principal,
        input.signal,
      );
      referenceFiles.push(
        ...[...loaded.images.map(({ source }) => source), ...loaded.documents].map(
          ({ displayPath }) => displayPath,
        ),
      );
      const built = importEvidence(operation, loaded, prepared);
      if (built === undefined) continue;
      imports.push(built.prepared);
      importDiagnostics.push(...built.diagnostics);
    }
    const writes = await this.geographyArtifacts({ geography }, input.signal, new RenderBudget());
    for (const [ordinal, imported] of imports.entries())
      writes.push(...(await buildImportArtifacts(imported, ordinal)));
    const artifacts = await this.artifacts.withAtomicChunkedWrites(
      this.resolver.get(input.workspaceId, input.principal),
      writes,
      (stored) => Promise.resolve([...stored]),
      input.signal,
    );
    return {
      geography,
      imports: imports.map(({ report }) => report),
      importDiagnostics,
      artifacts,
      filesScanned: [
        ...geography.flatMap(({ source }) =>
          source.kind === 'file' ? [source.evidence.displayPath] : [],
        ),
        ...referenceFiles,
      ],
    };
  }

  private async renderPreparedDiffAndStore(
    prepared: PreparedMapOperations,
    operations: readonly MapOperation[],
    options: Pick<MapRenderOptions, 'scale'> & { principal?: string; signal?: AbortSignal },
  ): Promise<StoredMapDiff> {
    const budget = new RenderBudget();
    const { snapshot, plan, validation } = prepared;
    const failedWorld =
      operations.some(({ kind }) => kind === 'create_world') &&
      generatedWorldOperationIds(plan).size === 0 &&
      plan.changes.length === 0;
    // A rolled-back generation has no proposed world. Never present inherited game geography
    // or all its province IDs as the result of a failed operation.
    const review: MapDiffReviewContext = {
      operationIds: plan.operations.map(({ id }) => id),
      affectedFiles: plan.changes.map(({ relativePath, operationIds, mediaType, content }) => ({
        relativePath,
        operationIds: [...operationIds],
        ...(mediaType === undefined ? {} : { mediaType }),
        deletion: content === null,
      })),
      unresolvedChoices: plan.blockers.map(({ code, message, operationId, details }) => ({
        code,
        message,
        operationId,
        ...(details === undefined ? {} : { details }),
      })),
      allocations: plan.allocations,
      validation,
    };
    if (failedWorld) {
      const report = mapValidationEvidence(snapshot, validation);
      const json = canonicalJson({ generated: false, blockers: plan.blockers });
      const emptyHash = sha256Bytes('');
      // No raster exists after a failed first generation. This empty internal bundle is never
      // published as an image; it carries only zero changed IDs to the normal result adapter.
      const bundle: MapDiffBundle = {
        width: 0,
        height: 0,
        png: Buffer.alloc(0),
        json,
        html: '',
        hashes: { png: emptyHash, json: sha256Bytes(json), html: emptyHash },
        changedProvinceIds: [],
        review,
        semantic: {
          definitions: [],
          stateMembership: [],
          regionMembership: [],
          states: [],
          ports: [],
          buildingPositions: [],
          unitPositions: [],
          weatherPositions: [],
          entityLocators: [],
          supplyNodes: [],
          railways: [],
          adjacencies: [],
          normalAdjacencies: [],
          supplyNodesChanged: false,
          railwaysChanged: false,
          adjacenciesChanged: false,
          normalAdjacenciesChanged: false,
        },
      };
      const artifacts = await this.artifacts.withAtomicChunkedWrites(
        this.resolver.get(snapshot.workspaceId, options.principal),
        [
          report,
          ...(await this.geographyArtifacts(prepared, options.signal, budget)),
          {
            name: 'map-generation-failure.json',
            mimeType: 'application/json',
            content: json,
            provenance: {
              ...report.provenance,
              kind: 'map-generation-failure',
              schemaVersion: 'map-generation-failure.v1',
            },
          },
        ],
        (stored) => Promise.resolve([...stored]),
        options.signal,
      );
      return {
        bundle,
        proposedBundle: bundle,
        plan,
        artifacts,
        revision: snapshot.revision,
        filesScanned: mapSourceEvidence(snapshot).map(({ displayPath }) => displayPath),
      };
    }
    const comparisonOverlays = [
      'adjacencies',
      'building-positions',
      'coastlines',
      'ports',
      'province-buildings',
      'railways',
      'resources',
      'state-buildings',
      'supply-nodes',
      'unit-positions',
      'victory-points',
      'weather-positions',
    ] as const;
    const freshWorld =
      operations.some(({ kind }) => kind === 'create_world') &&
      snapshot.index.provinceBitmapFile?.rootKind !== 'mod';
    const hasBeforeMap =
      !freshWorld &&
      (snapshot.index.raster !== undefined ||
        snapshot.index.diagnostics.some(({ code }) => code.startsWith('RENDER_')));
    const sameSize =
      snapshot.index.provinceBitmap !== undefined &&
      snapshot.index.provinceBitmap.width === plan.finalIndex.provinceBitmap?.width &&
      snapshot.index.provinceBitmap.height === plan.finalIndex.provinceBitmap.height;
    const [rawBundle, rawBeforeBundle, rawProposedBundle] = await Promise.all([
      sameSize && !freshWorld
        ? renderMapDiff(snapshot.index, plan.finalIndex, {
            ...(options.scale === undefined ? {} : { scale: options.scale }),
            ...(options.signal === undefined ? {} : { signal: options.signal }),
            budget,
            review,
          })
        : wholeMapDiff(plan.finalIndex, {
            ...(options.scale === undefined ? {} : { scale: options.scale }),
            ...(options.signal === undefined ? {} : { signal: options.signal }),
            budget,
            review,
          }),
      // A new world over a game without any map has nothing to draw as "before".
      hasBeforeMap
        ? renderMap(snapshot.index, {
            layer: 'state',
            overlays: [...comparisonOverlays],
            positionRecords: 'counts',
            ...(options.scale === undefined ? {} : { scale: options.scale }),
            ...(options.signal === undefined ? {} : { signal: options.signal }),
            budget,
          })
        : Promise.resolve(undefined),
      renderMap(plan.finalIndex, {
        layer: 'state',
        overlays: [...comparisonOverlays],
        positionRecords: 'counts',
        ...(options.scale === undefined ? {} : { scale: options.scale }),
        ...(options.signal === undefined ? {} : { signal: options.signal }),
        budget,
      }),
    ]);
    const completeSourceHashes = sourceHashes(snapshot);
    const sourceEvidence = boundedSourceHashEvidence(completeSourceHashes);
    const bundle = mapBundleWithSourceHashes(rawBundle, completeSourceHashes);
    const beforeBundle =
      rawBeforeBundle === undefined
        ? undefined
        : mapBundleWithSourceHashes(rawBeforeBundle, completeSourceHashes);
    const proposedBundle = mapBundleWithSourceHashes(rawProposedBundle, completeSourceHashes);
    const workspace = this.resolver.get(snapshot.workspaceId, options.principal);
    const provenance = {
      kind: 'map-diff-render',
      toolVersion: PACKAGE_VERSION,
      schemaVersion: 'map-diff.v1',
      sourceHashes: sourceEvidence.sourceHashes,
      renderProfile: { offline: true, scale: options.scale ?? 1 },
      metadata: {
        sourceHashInventory: sourceEvidence.inventory,
        operationIds: operations.map(({ id }) => id).sort(),
        blockers: plan.blockers.map(({ code, operationId }) => ({ code, operationId })),
        binding: 'artifact links and content hashes are included in the transaction plan hash',
      },
    };
    const comparisonProvenance = (phase: 'before' | 'proposed') => ({
      ...provenance,
      kind: 'map-comparison-render',
      schemaVersion: 'map-render.v1',
      renderProfile: {
        offline: true,
        phase,
        layer: 'state',
        overlays: comparisonOverlays,
        scale: options.scale ?? 1,
      },
      metadata: {
        ...provenance.metadata,
        phase,
        proposedFiles: plan.changes.map(({ relativePath }) => relativePath).sort(),
      },
    });
    const writes: ArtifactWrite[] = [
      mapValidationEvidence(snapshot, validation),
      {
        name: 'map-diff.png',
        mimeType: 'image/png',
        content: bundle.png,
        provenance,
      },
      {
        name: 'map-diff.json',
        mimeType: 'application/json',
        content: bundle.json,
        provenance,
      },
      {
        name: 'map-diff.html',
        mimeType: 'text/html',
        content: bundle.html,
        provenance,
      },
      {
        name: 'map-proposed.png',
        mimeType: 'image/png',
        content: proposedBundle.png,
        provenance: comparisonProvenance('proposed'),
      },
      {
        name: 'map-proposed.json',
        mimeType: 'application/json',
        content: proposedBundle.json,
        provenance: comparisonProvenance('proposed'),
      },
      {
        name: 'map-proposed.html',
        mimeType: 'text/html',
        content: proposedBundle.html,
        provenance: comparisonProvenance('proposed'),
      },
    ];
    if (beforeBundle !== undefined)
      writes.splice(
        3,
        0,
        {
          name: 'map-before.png',
          mimeType: 'image/png',
          content: beforeBundle.png,
          provenance: comparisonProvenance('before'),
        },
        {
          name: 'map-before.json',
          mimeType: 'application/json',
          content: beforeBundle.json,
          provenance: comparisonProvenance('before'),
        },
        {
          name: 'map-before.html',
          mimeType: 'text/html',
          content: beforeBundle.html,
          provenance: comparisonProvenance('before'),
        },
      );
    writes.push(...(await this.geographyArtifacts(prepared, options.signal, budget)));
    if (prepared.territory.reports.length > 0 || prepared.territory.quality !== undefined)
      writes.push({
        name: 'map-territory-report.json',
        mimeType: 'application/json',
        content: `${canonicalJson(territoryArtifactContent(prepared.territory.reports, prepared.territory.quality))}\n`,
        provenance: {
          ...provenance,
          kind: 'map-territory-report',
          schemaVersion: 'map-territory.v1',
        },
      });
    if (prepared.territory.reports.length > 0)
      writes.push({
        name: 'map-territory-assignment.json',
        mimeType: 'application/json',
        content: `${canonicalJson(territoryAssignmentContent(prepared.territory.reports, plan.finalIndex))}
`,
        provenance: {
          ...provenance,
          kind: 'map-territory-assignment',
          schemaVersion: 'map-territory-assignment.v1',
        },
      });
    for (const [ordinal, imported] of prepared.imports.entries())
      writes.push(...(await buildImportArtifacts(imported, ordinal)));
    if (plan.worldOutputs !== undefined)
      writes.push({
        name: 'map-world-outputs.json',
        mimeType: 'application/json',
        content: `${canonicalJson({ schemaVersion: 1, worlds: plan.worldOutputs.map(({ realms: _realms, ...outputs }) => outputs) })}\n`,
        provenance,
      });
    const realmWorlds = (plan.worldOutputs ?? []).flatMap(({ operationId, realms }) =>
      realms === undefined ? [] : [{ operationId, ...realms }],
    );
    if (realmWorlds.length > 0)
      writes.push({
        name: 'map-world-realms.json',
        mimeType: 'application/json',
        content: `${canonicalJson({ schemaVersion: 1, worlds: realmWorlds })}\n`,
        provenance,
      });
    const generatedWorlds = generatedWorldOperationIds(plan);
    if (generatedWorlds.size > 0)
      writes.push(
        ...(await buildWorldPreviewArtifacts({
          index: plan.finalIndex,
          references: prepared.referenceImages.filter(({ operationId }) =>
            generatedWorlds.has(operationId),
          ),
          diagnostics: validation.diagnostics,
          provenance,
          budget,
          ...(options.signal === undefined ? {} : { signal: options.signal }),
        })),
      );
    const artifacts = await this.artifacts.withAtomicChunkedWrites(
      workspace,
      writes,
      (stored) => Promise.resolve([...stored]),
      options.signal,
    );
    return {
      bundle,
      ...(beforeBundle === undefined ? {} : { beforeBundle }),
      proposedBundle,
      plan,
      artifacts,
      revision: snapshot.revision,
      filesScanned: mapSourceEvidence(snapshot).map(({ displayPath }) => displayPath),
    };
  }
}
