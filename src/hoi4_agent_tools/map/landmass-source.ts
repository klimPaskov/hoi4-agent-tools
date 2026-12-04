import type { ReferenceSourceEvidence } from '../core/bounded-source.js';
import { sha256Bytes } from '../core/canonical.js';
import { ServiceError } from '../core/result.js';
import { prepareSource, readBoundedFile, verifySource } from '../core/scanner.js';
import type { WorkspaceResolver } from '../core/workspace.js';
import type { PreparedLandmassMask } from './landmass.js';

/** Largest `add_landmass` mask image (a full-size 24-bit bitmap of the largest map fits). */
export const LANDMASS_MASK_MAX_BYTES = 256 * 1024 * 1024;

/**
 * Read an `add_landmass` mask image from the workspace's own mod root, through the same
 * canonical-path and stale-source checks as every other workspace source.
 */
export async function readLandmassMask(
  resolver: WorkspaceResolver,
  workspaceId: string,
  requestedPath: string,
  principal?: string,
  signal?: AbortSignal,
): Promise<{ prepared: PreparedLandmassMask; evidence: ReferenceSourceEvidence }> {
  const relativePath = requestedPath.replaceAll('\\', '/');
  if (!/\.(?:png|tga|dds|bmp)$/iu.test(relativePath) || relativePath.includes(':'))
    throw new ServiceError(
      'MAP_LANDMASS_MASK_PATH_INVALID',
      'maskImage.path must name a workspace-relative .png, .tga, .dds or .bmp file',
    );
  const resolved = await resolver.resolvePath(
    workspaceId,
    relativePath,
    'read',
    ['mod'],
    principal,
  );
  const source = await prepareSource(resolved.root, relativePath, signal);
  try {
    if (!source.metadata.isFile())
      throw new ServiceError('SOURCE_NOT_REGULAR_FILE', 'The mask image must be a regular file');
    if (source.metadata.size < 1 || source.metadata.size > LANDMASS_MASK_MAX_BYTES)
      throw new ServiceError(
        'MAP_LANDMASS_MASK_TOO_LARGE',
        `The mask image must hold between 1 byte and ${LANDMASS_MASK_MAX_BYTES} bytes`,
        { limit: LANDMASS_MASK_MAX_BYTES },
      );
    const bytes = await readBoundedFile(source.handle, LANDMASS_MASK_MAX_BYTES, signal);
    await verifySource(resolved.root, source);
    const sha256 = sha256Bytes(bytes);
    const displayPath = `mod:${relativePath}`;
    return {
      prepared: { displayPath, sha256, bytes },
      evidence: {
        absolutePath: source.canonicalPath,
        displayPath,
        relativePath,
        rootKind: resolved.root.kind,
        loadOrder: resolved.root.loadOrder,
        size: source.metadata.size,
        modifiedMs: source.metadata.mtimeMs,
        sha256,
      },
    };
  } finally {
    await source.handle.close();
  }
}
