import { z } from 'zod/v4';
import type { Diagnostic } from '../core/diagnostics.js';
import { ServiceError } from '../core/result.js';
import type { AddLandmassOperation } from '../schemas/landmass.js';
import type { PixelDiffBounds } from './bmp.js';
import { engineMapOperationSync, mapValidateRequest } from './engine-validation.js';
import type { PreparedGeography } from './geography/preparation.js';
import type { MapWorkspaceIndex } from './model.js';
import { nodeLocation } from '../core/source/index.js';
import { collectMapScriptReferences, mapReferenceScriptFile } from './references.js';

/**
 * `add_landmass` (packet T4) on the engine: `map.add_landmass` plans an island with relief in
 * open sea (provinces, heightmap, terrain, rivers, trees, normal and colour maps, states, its own
 * strategic region, weather, positions and supply) from the scanned map files and returns every
 * changed file. The map rewrite then validates the whole map against its baseline and writes the
 * plan as one transaction, as for every map operation. Nothing falls back to TypeScript.
 */

export const MAP_ADD_LANDMASS_OP = 'map.add_landmass';

export type { AddLandmassOperation };

/** The drawn mask of an operation, read by the service from inside the workspace roots. */
export interface PreparedLandmassMask {
  displayPath: string;
  sha256: string;
  bytes: Buffer;
}

const answerSchema = z
  .object({
    files: z.array(
      z
        .object({
          relativePath: z.string().min(1),
          beforeSha256: z.string().nullable(),
          length: z.number().int().min(0),
          mediaType: z.string().min(1),
        })
        .strict(),
    ),
    summary: z.record(z.string(), z.unknown()),
    warnings: z.array(z.looseObject({ code: z.string(), message: z.string() })),
    changedBounds: z
      .object({
        minX: z.number().int(),
        minY: z.number().int(),
        maxX: z.number().int(),
        maxY: z.number().int(),
        count: z.number().int().min(0),
      })
      .strict(),
  })
  .strict();

export interface LandmassChange {
  relativePath: string;
  content: Buffer;
  mediaType: string;
}

export interface LandmassPlan {
  changes: LandmassChange[];
  bounds: PixelDiffBounds;
  diagnostics: Diagnostic[];
  summary: Record<string, unknown>;
}

/** Typed arrays as plain arrays, so the resolved geography reads the same in the engine. */
function plainGeography(geography: PreparedGeography['geography']): unknown {
  return JSON.parse(
    JSON.stringify(geography, (_key, value: unknown) =>
      ArrayBuffer.isView(value) && !(value instanceof DataView)
        ? Array.from(value as unknown as ArrayLike<number>)
        : value instanceof Map
          ? undefined
          : value,
    ),
  );
}

/** The English names an island writes: its states, their capitals' victory points and its region. */
export function landmassLocalisation(
  operation: AddLandmassOperation,
  summary: Record<string, unknown>,
): Array<{ key: string; value: string; file: string }> {
  const file =
    operation.localisation?.file ??
    `localisation/english/map_landmass_${operation.id.replace(/[^A-Za-z0-9_]/gu, '_').toLowerCase()}_l_english.yml`;
  const region = Number(summary.strategicRegion);
  const regionName = operation.region.name ?? 'Island';
  const states =
    (summary.stateCapitals as
      Array<{ state: number; capital: number; victoryPoints: boolean }> | undefined) ?? [];
  const entries: Array<{ key: string; value: string; file: string }> = [];
  states.forEach(({ state, capital, victoryPoints }, index) => {
    const name =
      operation.states.names?.[index] ??
      (states.length === 1 ? regionName : `${regionName} ${index + 1}`);
    entries.push({ key: `STATE_${state}`, value: name, file });
    if (victoryPoints) entries.push({ key: `VICTORY_POINTS_${capital}`, value: name, file });
  });
  if (Number.isInteger(region))
    entries.push({ key: `STRATEGICREGION_${region}`, value: regionName, file });
  return entries;
}

export function planAddLandmass(
  index: MapWorkspaceIndex,
  operation: AddLandmassOperation,
  geography: PreparedGeography | undefined,
  mask: PreparedLandmassMask | undefined,
): LandmassPlan {
  if (geography === undefined)
    throw new ServiceError(
      'MAP_GEOGRAPHY_NOT_PREPARED',
      'Geography models must be prepared by the authorized workspace service',
    );
  if (!geography.valid)
    throw new ServiceError(
      'MAP_GEOGRAPHY_INVALID',
      'The island geography has errors; fix them (see the MAP_GEOGRAPHY_* diagnostics) before adding it',
      { modelHash: geography.geography.hash },
    );
  if ((operation.maskImage === undefined) !== (mask === undefined))
    throw new ServiceError('MAP_LANDMASS_MASK_NOT_PREPARED', 'The mask image was not prepared');
  const request = mapValidateRequest(index);
  // The localisation file is the adapter's (it writes the names); the engine plans the map only.
  const {
    geography: _inline,
    geographyPath: _path,
    maskImage,
    localisation: _localisation,
    ...rest
  } = operation;
  const body = {
    files: request.body.files,
    sourceRoots: request.body.sourceRoots,
    operation: {
      ...rest,
      geography: plainGeography(geography.geography),
      ...(maskImage === undefined || mask === undefined
        ? {}
        : {
            maskImage: {
              displayPath: mask.displayPath,
              sha256: mask.sha256,
              size: mask.bytes.length,
              x: maskImage.x,
              y: maskImage.y,
            },
          }),
    },
  };
  const payload =
    mask === undefined ? request.payload : Buffer.concat([request.payload, mask.bytes]);
  const plan = engineMapOperationSync(
    MAP_ADD_LANDMASS_OP,
    { body, payload },
    answerSchema,
    (bytes, answer) => {
      const changes: LandmassChange[] = [];
      let at = 0;
      for (const file of answer.files) {
        if (at + file.length > bytes.length)
          throw new ServiceError(
            'ENGINE_UNAVAILABLE',
            'hoi4-engine map.add_landmass answered a short payload',
            {
              op: MAP_ADD_LANDMASS_OP,
              reason: 'invalid_output',
            },
          );
        changes.push({
          relativePath: file.relativePath,
          content: Buffer.from(bytes.subarray(at, at + file.length)),
          mediaType: file.mediaType,
        });
        at += file.length;
      }
      const diagnostics: Diagnostic[] = answer.warnings.map((warning) => ({
        code: warning.code,
        severity: warning.severity === 'info' ? 'info' : 'warning',
        category: 'map',
        message: warning.message,
        operationId: operation.id,
        ...(typeof warning.details === 'object' && warning.details !== null
          ? { details: warning.details as Record<string, unknown> }
          : {}),
      }));
      diagnostics.push({
        code: 'MAP_LANDMASS_ADDED',
        severity: 'info',
        category: 'map',
        message: `Added an island of ${String((answer.summary.provinces as { land?: number } | undefined)?.land ?? 0)} land province(s) with its own strategic region ${String(answer.summary.strategicRegion)}`,
        operationId: operation.id,
        details: answer.summary,
      });
      return { changes, bounds: answer.changedBounds, diagnostics, summary: answer.summary };
    },
  );
  const absorbed = plan.summary.seaProvincesAbsorbed;
  if (Array.isArray(absorbed) && absorbed.length > 0)
    refuseAbsorbedSeaReferences(
      index.sourceFiles,
      absorbed.filter((id): id is number => typeof id === 'number'),
    );
  return plan;
}

/** A script reference to a sea province the island absorbs. */
export interface AbsorbedSeaReference {
  province: number;
  file: string;
  key: string;
  line: number;
}

/**
 * Script files read for references to an absorbed sea province: the map reference folders
 * (`MAP_REFERENCE_SCRIPT_PATTERNS`: events, focuses, decisions, scripted helpers, on-actions,
 * ideas, characters, AI, country and unit history) and every other script under `common/`.
 */
export function absorbedSeaScriptFile(relativePath: string): boolean {
  return (
    mapReferenceScriptFile(relativePath) ||
    /^common\/.+\.txt$/iu.test(relativePath.replaceAll('\\', '/'))
  );
}

/**
 * Name lists (division, ship, railway gun and country name files) key their entries by number
 * and never name a province. The base game ships some that do not parse, such as
 * `common/units/names_divisions/FIN_names_divisions.txt`, so their numbers are no reference
 * (issue 357).
 */
function nameListFile(relativePath: string): boolean {
  return /^common\/(?:units\/names[^/]*|names)\//iu.test(relativePath.replaceAll('\\', '/'));
}

/** Whether `text` holds `id` as a whole number token (not part of a longer number, word or decimal). */
function namesNumber(text: string, id: number): number | undefined {
  const match = new RegExp(`(?<![\\w.])${String(id)}(?![\\w.])`, 'u').exec(text);
  return match === null ? undefined : text.slice(0, match.index).split('\n').length;
}

/**
 * Script and unit-history references to the sea provinces an island absorbs
 * (`absorbCoveredSeaProvinces`): fleets based or located there, and every event, focus, decision,
 * scripted helper, on-action, idea, AI strategy, country history or other `common/` script that
 * names the province. A file that does not parse is searched as text instead: it counts as a
 * reference when it holds the province id as a whole number. The engine refuses the map-side
 * references itself; these lie outside the map files.
 */
export function absorbedSeaReferences(
  files: Parameters<typeof collectMapScriptReferences>[0],
  provinces: readonly number[],
): { references: AbsorbedSeaReference[]; unparsable: AbsorbedSeaReference[] } {
  const wanted = new Set(provinces);
  const { references, unparsable } = collectMapScriptReferences(files, absorbedSeaScriptFile);
  return {
    references: references
      .filter(({ entity, id }) => entity === 'province' && wanted.has(id))
      .map(({ id, file, key, document, node }) => ({
        province: id,
        file: file.displayPath,
        key,
        line: nodeLocation(document, node).start.line,
      })),
    unparsable: unparsable.flatMap(({ file }) => {
      if (nameListFile(file.relativePath)) return [];
      const text = file.bytes.toString('latin1');
      return provinces.flatMap((province) => {
        const line = namesNumber(text, province);
        return line === undefined
          ? []
          : [{ province, file: file.displayPath, key: '(unparsable file)', line }];
      });
    }),
  };
}

/**
 * Refuses the island when a script uses an absorbed sea province, or may: a script that does not
 * parse and holds the province id.
 */
export function refuseAbsorbedSeaReferences(
  files: Parameters<typeof collectMapScriptReferences>[0],
  provinces: readonly number[],
): void {
  const { references, unparsable } = absorbedSeaReferences(files, provinces);
  if (references.length > 0)
    throw new ServiceError(
      'MAP_LANDMASS_SEA_REFERENCED',
      `Sea province(s) ${[...new Set(references.map(({ province }) => province))].join(', ')} that the island would absorb are named by ${String(references.length)} script or unit-history reference(s); remove them or move the island`,
      { references },
    );
  if (unparsable.length > 0)
    throw new ServiceError(
      'MAP_LANDMASS_SEA_REFERENCED',
      `${String(unparsable.length)} script file(s) that do not parse hold the id of a sea province the island would absorb, so a reference cannot be ruled out; fix or check them first`,
      { provinces, unparsable },
    );
}
