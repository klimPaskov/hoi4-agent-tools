import { canonicalJson } from './canonical.js';
import type { CoreEngine } from './engine.js';
import { ServiceError } from './result.js';
import type { OperationContext } from './operation-context.js';

const artifactResourceLimit = 1_048_576;
/**
 * A read of an image with no offset or length selector returns the whole file up to this size, so
 * the picture a client shows is never a PNG cut at the chunk size. Larger images stay chunked and
 * say so (`complete: false`, a continuation URI), and the tool result names their chunk count.
 */
export const artifactImageWholeReadLimit = 16_777_216;
const artifactChunkMetadataKey = 'io.github.hoops-mccann-dev/hoi4-agent-tools.artifact-byte-range';
const fatalUtf8Decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

export const artifactResourceDefinition = {
  name: 'artifact',
  uriTemplate: 'hoi4-agent://workspace/{workspaceId}/artifact/{sha256}/{provenanceHash}/{name}',
  title: 'HOI4 review artifact',
  description:
    'Complete plans, diagnostics, layouts, previews, event graphs, routes, state and scope reports, comparisons, and diffs. Reads accept zero-based byte offset and positive byte length query selectors; each response reports its exact byte range and continuation URI in _meta. Any other content over 1 MiB is partial: check complete in _meta and follow continuationUri. A read of an image without selectors returns the whole file up to 16 MiB.',
  _meta: {
    [artifactChunkMetadataKey]: {
      version: 1,
      unit: 'byte',
      maxChunkSize: artifactResourceLimit,
      imageWholeReadLimit: artifactImageWholeReadLimit,
      selectors: {
        offset: { type: 'integer', minimum: 0, default: 0 },
        length: {
          type: 'integer',
          minimum: 1,
          maximum: artifactResourceLimit,
          default: artifactResourceLimit,
        },
        metadata: { type: 'string', enum: ['manifest'], optional: true },
      },
    },
  },
} as const;

/**
 * What a client must know before it reads an artifact link: the sentence is empty when one read
 * returns the whole file, and otherwise names the total size and the number of chunks.
 */
export function artifactPartialReadNotice(artifact: {
  mimeType: string;
  size?: number | undefined;
}): string | undefined {
  const size = artifact.size;
  if (size === undefined || size <= artifactResourceLimit) return undefined;
  const wholeImage =
    artifact.mimeType.startsWith('image/') &&
    artifact.mimeType !== 'image/svg+xml' &&
    size <= artifactImageWholeReadLimit;
  if (wholeImage) return undefined;
  const chunks = Math.ceil(size / artifactResourceLimit);
  return `Partial read: ${size} bytes in total, so one read returns only the first ${artifactResourceLimit} bytes. Read all ${chunks} chunks by following continuationUri in each response's _meta until complete is true.`;
}

function assertResourceSelectors(uri: URL, allowed: readonly string[]): void {
  if (uri.hash !== '' || uri.username !== '' || uri.password !== '' || uri.port !== '') {
    throw new ServiceError('RESOURCE_URI_INVALID', 'Resource URI is not canonical');
  }
  const allowedNames = new Set(allowed);
  const seen = new Set<string>();
  for (const name of uri.searchParams.keys()) {
    if (!allowedNames.has(name)) {
      throw new ServiceError('RESOURCE_SELECTOR_INVALID', 'Resource selector is not supported');
    }
    if (seen.has(name)) {
      throw new ServiceError('RESOURCE_SELECTOR_INVALID', 'Resource selectors may not be repeated');
    }
    seen.add(name);
  }
}

function contentArtifactUri(uri: URL): string {
  const contentUri = new URL(uri);
  contentUri.search = '';
  contentUri.hash = '';
  return contentUri.href;
}

function exactUtf8Text(bytes: Buffer): string | undefined {
  try {
    const text = fatalUtf8Decoder.decode(bytes);
    return Buffer.from(text, 'utf8').equals(bytes) ? text : undefined;
  } catch {
    return undefined;
  }
}

function artifactRangeParameter(
  uri: URL,
  name: 'offset' | 'length',
  fallback: number,
  minimum: number,
  maximum = Number.MAX_SAFE_INTEGER,
): number {
  const raw = uri.searchParams.get(name);
  if (raw === null) return fallback;
  if (!/^\d+$/u.test(raw)) {
    throw new ServiceError('ARTIFACT_RANGE_INVALID', 'Artifact byte range is invalid');
  }
  const value = Number(raw);
  if (!Number.isSafeInteger(value) || value < minimum || value > maximum) {
    throw new ServiceError('ARTIFACT_RANGE_INVALID', 'Artifact byte range is invalid');
  }
  return value;
}

function artifactChunkMetadata(
  uri: URL,
  metadata: 'manifest' | null,
  totalSize: number,
  offset: number,
  returnedLength: number,
  requestedLength: number,
): Record<string, unknown> {
  const endExclusive = offset + returnedLength;
  let continuationUri: string | null = null;
  if (endExclusive < totalSize) {
    const continuation = new URL(contentArtifactUri(uri));
    continuation.searchParams.set('offset', String(endExclusive));
    continuation.searchParams.set('length', String(requestedLength));
    if (metadata !== null) continuation.searchParams.set('metadata', metadata);
    continuationUri = continuation.href;
  }
  return {
    [artifactChunkMetadataKey]: {
      version: 1,
      unit: 'byte',
      totalSize,
      returnedRange: { offset, length: returnedLength, endExclusive },
      complete: offset === 0 && returnedLength === totalSize,
      continuationUri,
    },
  };
}

export type ArtifactResourceContent = {
  uri: string;
  mimeType: string;
  _meta: Record<string, unknown>;
} & ({ text: string; blob?: never } | { blob: string; text?: never });

/** Shared bounded resource reader. URI ownership never supplies a principal or root grant. */
export async function readArtifactResource(
  engine: CoreEngine,
  uriInput: string,
  context: OperationContext,
  signal: AbortSignal,
): Promise<{ contents: ArtifactResourceContent[] }> {
  signal.throwIfAborted();
  let uri: URL;
  let workspaceId: string;
  try {
    if (uriInput.length > 8192) throw new Error('URI exceeds the resource limit');
    uri = new URL(uriInput);
    const segments = uri.pathname.split('/');
    if (
      uri.protocol !== 'hoi4-agent:' ||
      uri.hostname !== 'workspace' ||
      segments.length !== 6 ||
      segments[0] !== '' ||
      segments[2] !== 'artifact' ||
      segments.some((segment, index) => index !== 0 && segment === '')
    )
      throw new Error('Invalid resource path');
    workspaceId = decodeURIComponent(segments[1]!);
  } catch {
    throw new ServiceError('RESOURCE_URI_INVALID', 'Resource URI is invalid');
  }
  signal.throwIfAborted();
  assertResourceSelectors(uri, ['offset', 'length', 'metadata']);
  const workspace = engine.resolver.get(workspaceId, context.principal);
  const offset = artifactRangeParameter(uri, 'offset', 0, 0);
  const length = artifactRangeParameter(
    uri,
    'length',
    artifactResourceLimit,
    1,
    artifactResourceLimit,
  );
  const metadata = uri.searchParams.get('metadata');
  if (metadata !== null && metadata !== 'manifest') {
    throw new ServiceError('ARTIFACT_METADATA_INVALID', 'Artifact metadata selector is invalid');
  }
  if (metadata === 'manifest') {
    const described = await engine.artifacts.describe(workspace, contentArtifactUri(uri), signal);
    const { path: artifactPath, ...publicManifest } = described;
    void artifactPath;
    const manifestBytes = Buffer.from(`${canonicalJson(publicManifest)}\n`, 'utf8');
    const start = Math.min(offset, manifestBytes.length);
    const selected = manifestBytes.subarray(start, Math.min(manifestBytes.length, start + length));
    const complete = start === 0 && selected.length === manifestBytes.length;
    const _meta = artifactChunkMetadata(
      uri,
      metadata,
      manifestBytes.length,
      start,
      selected.length,
      length,
    );
    return {
      contents: [
        complete
          ? {
              uri: uri.href,
              mimeType: 'application/json',
              text: selected.toString('utf8'),
              _meta,
            }
          : {
              uri: uri.href,
              mimeType: 'application/json',
              blob: selected.toString('base64'),
              _meta,
            },
      ],
    };
  }
  let artifact = await engine.artifacts.read(
    workspace,
    contentArtifactUri(uri),
    { offset, length },
    signal,
  );
  const wholeImageRead =
    artifact.mimeType.startsWith('image/') &&
    artifact.mimeType !== 'image/svg+xml' &&
    !uri.searchParams.has('offset') &&
    !uri.searchParams.has('length') &&
    artifact.totalSize > artifact.bytes.length &&
    artifact.totalSize <= artifactImageWholeReadLimit;
  if (wholeImageRead) {
    artifact = await engine.artifacts.read(workspace, contentArtifactUri(uri), undefined, signal);
  }
  const textual =
    artifact.mimeType.startsWith('text/') ||
    artifact.mimeType === 'application/json' ||
    artifact.mimeType === 'image/svg+xml';
  const start = Math.min(offset, artifact.totalSize);
  const complete = start === 0 && artifact.bytes.length === artifact.totalSize;
  const text = textual && complete ? exactUtf8Text(artifact.bytes) : undefined;
  const _meta = artifactChunkMetadata(
    uri,
    metadata,
    artifact.totalSize,
    start,
    artifact.bytes.length,
    length,
  );
  return {
    contents: [
      text !== undefined
        ? { uri: uri.href, mimeType: artifact.mimeType, text, _meta }
        : {
            uri: uri.href,
            mimeType: artifact.mimeType,
            blob: artifact.bytes.toString('base64'),
            _meta,
          },
    ],
  };
}
