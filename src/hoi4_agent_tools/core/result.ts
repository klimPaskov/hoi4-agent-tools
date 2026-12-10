import type { Diagnostic } from './diagnostics.js';

export const MAX_INLINE_ARTIFACT_LINKS = 32;

export type ServiceStatus = 'ok' | 'blocked' | 'error';

export interface ArtifactLink {
  uri: string;
  name: string;
  mimeType: string;
  size?: number;
  sha256?: string;
  description?: string;
}

export interface ValidationSummary {
  passed: boolean;
  checks: Array<{
    id: string;
    passed: boolean;
    message: string;
  }>;
}

export interface ServiceResult<T = Record<string, never>> {
  status: ServiceStatus;
  code: string;
  workspaceId: string;
  filesScanned: string[];
  proposedFiles: string[];
  changedFiles: string[];
  diagnostics: Diagnostic[];
  artifacts: ArtifactLink[];
  validation: ValidationSummary;
  blockers: Array<{ code: string; message: string; details?: Record<string, unknown> }>;
  data: T;
}

export function emptyServiceResult<T>(workspaceId: string, data: T): ServiceResult<T> {
  return {
    status: 'ok',
    code: 'OK',
    workspaceId,
    filesScanned: [],
    proposedFiles: [],
    changedFiles: [],
    diagnostics: [],
    artifacts: [],
    validation: { passed: true, checks: [] },
    blockers: [],
    data,
  };
}

export class ServiceError extends Error {
  public constructor(
    public readonly code: string,
    message: string,
    public readonly details: Record<string, unknown> = {},
  ) {
    super(message);
    this.name = 'ServiceError';
  }
}

const MAX_INCOMPLETE_RENDER_BLOCKERS = 10;

/**
 * A render whose diagnostics hold an error or blocker, for example a missing icon sprite or font,
 * draws a picture that lacks parts. It answers `blocked` with `data.incomplete: true`, a failed
 * validation and the first findings as blockers. The picture, the artifacts and every diagnostic
 * stay in the result, so a caller sees both. Call it with the full diagnostic list, before any cap.
 * The onlyCodes set limits the findings that count to the ones that leave the picture without a part.
 */
export function markIncompleteRender<T extends object>(
  result: ServiceResult<T>,
  diagnostics: readonly Diagnostic[],
  onlyCodes?: ReadonlySet<string>,
): ServiceResult<T> {
  const blocking = diagnostics.filter(
    ({ severity, code }) =>
      (severity === 'error' || severity === 'blocker') &&
      (onlyCodes === undefined || onlyCodes.has(code)),
  );
  if (blocking.length === 0 || result.status !== 'ok') return result;
  result.status = 'blocked';
  result.validation.passed = false;
  (result.data as Record<string, unknown>).incomplete = true;
  result.blockers = [
    ...result.blockers,
    ...blocking.slice(0, MAX_INCOMPLETE_RENDER_BLOCKERS).map(({ code, message }) => ({
      code,
      message: `The picture is incomplete: ${message}`,
    })),
  ];
  return result;
}
