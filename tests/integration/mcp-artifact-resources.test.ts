import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import { afterEach, describe, expect, it } from 'vitest';
import {
  ArtifactStore,
  type ChunkedArtifactIndex,
} from '../../src/hoi4_agent_tools/core/artifacts.js';
import {
  artifactImageWholeReadLimit,
  artifactPartialReadNotice,
} from '../../src/hoi4_agent_tools/core/artifact-resource.js';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { toolResult } from '../../src/hoi4_agent_tools/core/operation-result.js';
import { emptyServiceResult } from '../../src/hoi4_agent_tools/core/result.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';

const cleanup: Array<() => Promise<void>> = [];
const resourceChunkBytes = 1_048_576;
const artifactChunkMetadataKey = 'io.github.hoops-mccann-dev/hoi4-agent-tools.artifact-byte-range';

interface ArtifactByteRangeMetadata {
  version: number;
  unit: string;
  totalSize: number;
  returnedRange: { offset: number; length: number; endExclusive: number };
  complete: boolean;
  continuationUri: string | null;
}

function byteRangeMetadata(
  content: { _meta?: Record<string, unknown> | undefined } | undefined,
): ArtifactByteRangeMetadata {
  const metadata = content?._meta?.[artifactChunkMetadataKey];
  if (metadata === null || typeof metadata !== 'object') {
    throw new Error('Artifact byte-range metadata is missing');
  }
  return metadata as ArtifactByteRangeMetadata;
}

afterEach(async () => Promise.all(cleanup.splice(0).map((callback) => callback())));

describe('MCP artifact resources', () => {
  it('returns partial textual byte ranges as base64 without corrupting split UTF-8 code points', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'hoi4-agent-resource-range-'));
    const mod = path.join(root, 'mod');
    const artifactRoot = path.join(root, 'artifacts');
    await Promise.all([mkdir(mod), mkdir(artifactRoot)]);
    const configuration = serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'server-state'),
      storageRoots: [artifactRoot],
      workspaces: [{ id: 'range', name: 'Range', root: mod, artifactRoot }],
    });
    const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
    const workspace = engine.resolver.get('range');
    const splitCodePoint = Buffer.from([0xf0, 0x9f, 0x98, 0x80]);
    const bytes = Buffer.concat([
      Buffer.alloc(resourceChunkBytes - 1, 0x61),
      splitCodePoint,
      Buffer.from('tail', 'utf8'),
    ]);
    const artifact = await engine.artifacts.put(
      workspace,
      'utf8-boundary.txt',
      'text/plain',
      bytes,
      {
        kind: 'test',
        toolVersion: 'test',
        schemaVersion: 'test.v1',
        sourceHashes: Object.fromEntries(
          Array.from({ length: 150 }, (_, index) => [
            `localisation/english/source-${index}.yml`,
            sha256Bytes(String(index)),
          ]),
        ),
      },
      'd'.repeat(4_096),
    );
    const invalidUtf8Artifact = await engine.artifacts.put(
      workspace,
      'invalid-utf8.txt',
      'text/plain',
      Buffer.from([0xff]),
      {
        kind: 'test',
        toolVersion: 'test',
        schemaVersion: 'test.v1',
        sourceHashes: {},
      },
    );
    const smallText = 'complete small resource\n';
    const smallTextArtifact = await engine.artifacts.put(
      workspace,
      'small.txt',
      'text/plain',
      Buffer.from(smallText, 'utf8'),
      {
        kind: 'test',
        toolVersion: 'test',
        schemaVersion: 'test.v1',
        sourceHashes: {},
      },
    );
    const server = createMcpServer(engine);
    const client = new Client({ name: 'artifact-range-test', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    await server.connect(serverTransport as unknown as Transport);
    await client.connect(clientTransport as unknown as Transport);
    cleanup.push(
      async () => client.close(),
      async () => server.close(),
      async () => rm(root, { recursive: true, force: true }),
    );

    const provenanceUri = new URL(artifact.uri);
    provenanceUri.searchParams.set('metadata', 'manifest');
    const provenanceResource = await client.readResource({ uri: provenanceUri.href });
    const provenanceContent = provenanceResource.contents[0];
    expect(provenanceContent !== undefined && 'text' in provenanceContent).toBe(true);
    const provenanceText =
      provenanceContent !== undefined && 'text' in provenanceContent ? provenanceContent.text : '';
    const provenanceManifest = JSON.parse(provenanceText) as {
      description: string;
      provenance: { sourceHashes: Record<string, string> };
    };
    expect(provenanceManifest.description).toHaveLength(4_096);
    expect(Object.keys(provenanceManifest.provenance.sourceHashes)).toHaveLength(150);
    expect(byteRangeMetadata(provenanceContent)).toEqual({
      version: 1,
      unit: 'byte',
      totalSize: Buffer.byteLength(provenanceText, 'utf8'),
      returnedRange: {
        offset: 0,
        length: Buffer.byteLength(provenanceText, 'utf8'),
        endExclusive: Buffer.byteLength(provenanceText, 'utf8'),
      },
      complete: true,
      continuationUri: null,
    });

    const partialManifest = await client.readResource({
      uri: `${artifact.uri}?metadata=manifest&length=1`,
    });
    const partialManifestContent = partialManifest.contents[0];
    expect(partialManifestContent !== undefined && 'blob' in partialManifestContent).toBe(true);
    expect(
      Buffer.from(
        partialManifestContent !== undefined && 'blob' in partialManifestContent
          ? partialManifestContent.blob
          : '',
        'base64',
      ),
    ).toEqual(Buffer.from(provenanceText, 'utf8').subarray(0, 1));
    expect(byteRangeMetadata(partialManifestContent)).toMatchObject({
      totalSize: Buffer.byteLength(provenanceText, 'utf8'),
      returnedRange: { offset: 0, length: 1, endExclusive: 1 },
      complete: false,
      continuationUri: `${artifact.uri}?offset=1&length=1&metadata=manifest`,
    });

    const first = await client.readResource({ uri: artifact.uri });
    const firstContent = first.contents[0];
    expect(firstContent).toMatchObject({ mimeType: 'text/plain' });
    expect(firstContent !== undefined && 'blob' in firstContent).toBe(true);
    const firstBytes = Buffer.from(
      firstContent !== undefined && 'blob' in firstContent ? firstContent.blob : '',
      'base64',
    );
    expect(firstBytes).toEqual(bytes.subarray(0, resourceChunkBytes));
    const firstMetadata = byteRangeMetadata(firstContent);
    expect(firstMetadata).toEqual({
      version: 1,
      unit: 'byte',
      totalSize: bytes.length,
      returnedRange: {
        offset: 0,
        length: resourceChunkBytes,
        endExclusive: resourceChunkBytes,
      },
      complete: false,
      continuationUri: `${artifact.uri}?offset=${resourceChunkBytes}&length=${resourceChunkBytes}`,
    });
    const repeated = await client.readResource({ uri: artifact.uri });
    expect(repeated.contents[0]).toEqual(firstContent);

    const remainder = await client.readResource({ uri: firstMetadata.continuationUri! });
    const remainderContent = remainder.contents[0];
    expect(remainderContent !== undefined && 'blob' in remainderContent).toBe(true);
    const remainderBytes = Buffer.from(
      remainderContent !== undefined && 'blob' in remainderContent ? remainderContent.blob : '',
      'base64',
    );
    const reconstructed = Buffer.concat([firstBytes, remainderBytes]);
    expect(reconstructed).toEqual(bytes);
    expect(sha256Bytes(reconstructed)).toBe(sha256Bytes(bytes));
    expect(byteRangeMetadata(remainderContent)).toEqual({
      version: 1,
      unit: 'byte',
      totalSize: bytes.length,
      returnedRange: {
        offset: resourceChunkBytes,
        length: bytes.length - resourceChunkBytes,
        endExclusive: bytes.length,
      },
      complete: false,
      continuationUri: null,
    });

    const completeSmallText = await client.readResource({ uri: smallTextArtifact.uri });
    const completeSmallTextContent = completeSmallText.contents[0];
    expect(completeSmallTextContent).toMatchObject({ mimeType: 'text/plain', text: smallText });
    expect(byteRangeMetadata(completeSmallTextContent)).toEqual({
      version: 1,
      unit: 'byte',
      totalSize: Buffer.byteLength(smallText, 'utf8'),
      returnedRange: {
        offset: 0,
        length: Buffer.byteLength(smallText, 'utf8'),
        endExclusive: Buffer.byteLength(smallText, 'utf8'),
      },
      complete: true,
      continuationUri: null,
    });

    const invalidUtf8 = await client.readResource({ uri: invalidUtf8Artifact.uri });
    const invalidUtf8Content = invalidUtf8.contents[0];
    expect(invalidUtf8Content !== undefined && 'blob' in invalidUtf8Content).toBe(true);
    expect(
      Buffer.from(
        invalidUtf8Content !== undefined && 'blob' in invalidUtf8Content
          ? invalidUtf8Content.blob
          : '',
        'base64',
      ),
    ).toEqual(Buffer.from([0xff]));

    await expect(client.readResource({ uri: `${artifact.uri}?offset=0&offset=1` })).rejects.toThrow(
      /repeated/u,
    );
    await expect(client.readResource({ uri: `${artifact.uri}?unknown=1` })).rejects.toThrow(
      /not supported/u,
    );
    await expect(
      client.readResource({ uri: `${artifact.uri}?length=${resourceChunkBytes + 1}` }),
    ).rejects.toThrow(/byte range/u);
    await expect(client.readResource({ uri: `${artifact.uri}#fragment` })).rejects.toThrow(
      /canonical/u,
    );
  });

  it('exposes an oversized logical artifact as an exact linked resource bundle', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'hoi4-agent-resource-bundle-'));
    const mod = path.join(root, 'mod');
    const artifactRoot = path.join(root, 'artifacts');
    await Promise.all([mkdir(mod), mkdir(artifactRoot)]);
    const configuration = serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'server-state'),
      storageRoots: [artifactRoot],
      workspaces: [{ id: 'bundle', name: 'Bundle', root: mod, artifactRoot }],
    });
    const store = new ArtifactStore(1_000_000, 100, 16_384);
    const engine = new CoreEngine(await WorkspaceResolver.create(configuration), {
      artifacts: store,
    });
    const workspace = engine.resolver.get('bundle');
    const original = Buffer.from('resource🙂boundary\n'.repeat(4_000), 'utf8');
    const logical = await store.putChunked(
      workspace,
      'complete-graph.json',
      'application/json',
      original,
      {
        kind: 'resource-bundle-test',
        toolVersion: 'test',
        schemaVersion: 'bundle.v1',
        sourceHashes: {},
      },
    );
    const server = createMcpServer(engine);
    const client = new Client({ name: 'artifact-bundle-test', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    await server.connect(serverTransport as unknown as Transport);
    await client.connect(clientTransport as unknown as Transport);
    cleanup.push(
      async () => client.close(),
      async () => server.close(),
      async () => rm(root, { recursive: true, force: true }),
    );

    const indexResource = await client.readResource({ uri: logical.uri });
    const indexContent = indexResource.contents[0];
    expect(indexContent !== undefined && 'text' in indexContent).toBe(true);
    const index = JSON.parse(
      indexContent !== undefined && 'text' in indexContent ? indexContent.text : '',
    ) as ChunkedArtifactIndex;
    expect(index.original).toMatchObject({
      name: 'complete-graph.json',
      mimeType: 'application/json',
      size: original.length,
      sha256: sha256Bytes(original),
    });

    const reconstructed: Buffer[] = [];
    for (const chunk of index.chunks) {
      const resource = await client.readResource({ uri: chunk.uri });
      const content = resource.contents[0];
      expect(content !== undefined && 'blob' in content).toBe(true);
      const bytes = Buffer.from(
        content !== undefined && 'blob' in content ? content.blob : '',
        'base64',
      );
      expect(bytes).toHaveLength(chunk.length);
      expect(sha256Bytes(bytes)).toBe(chunk.sha256);
      reconstructed.push(bytes);
    }
    expect(Buffer.concat(reconstructed)).toEqual(original);
  });

  it('returns a reconstructable chunk index when gui_inspect produces a large graph', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'hoi4-agent-gui-graph-bundle-'));
    const mod = path.join(root, 'mod');
    const interfaceRoot = path.join(mod, 'interface');
    const artifactRoot = path.join(root, 'artifacts');
    await Promise.all([
      mkdir(interfaceRoot, { recursive: true }),
      mkdir(artifactRoot, { recursive: true }),
    ]);
    const nodeCount = 1_600;
    const retainedMarker = 'synthetic detail '.repeat(12);
    const children = Array.from(
      { length: nodeCount },
      (_, index) =>
        `iconType = { name = "generated_icon_${index}" position = { x = ${index % 30} y = ${Math.floor(index / 30)} } size = { width = 8 height = 8 } tooltip = "GENERATED_TOOLTIP_${index}" unknown_${index} = { retained = yes detail = "${retainedMarker}" } }`,
    ).join('\n');
    await writeFile(
      path.join(interfaceRoot, 'large.gui'),
      `guiTypes = { containerWindowType = { name = "large_window" size = { width = 640 height = 480 } ${children} } }\n`,
    );
    const configuration = serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'server-state'),
      storageRoots: [artifactRoot],
      workspaces: [{ id: 'gui-bundle', name: 'GUI bundle', root: mod, artifactRoot }],
      artifactMaxBytes: 67_108_864,
      artifactMaxEntries: 1_000,
      artifactMaxSingleBytes: 1_048_576,
    });
    // Use the real server policy: fixed-entry workers reconstruct configured limits,
    // rather than inheriting an in-process test-only ArtifactStore instance.
    const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
    const server = createMcpServer(engine);
    const client = new Client({ name: 'gui-graph-bundle-test', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    await server.connect(serverTransport as unknown as Transport);
    await client.connect(clientTransport as unknown as Transport);
    cleanup.push(
      async () => client.close(),
      async () => server.close(),
      async () => rm(root, { recursive: true, force: true }),
    );

    const scanned = await client.callTool({
      name: 'hoi4.gui_inspect',
      arguments: { workspaceId: 'gui-bundle' },
    });
    const output = scanned.structuredContent as {
      status: string;
      artifacts: Array<{ uri: string; name: string }>;
      data: { complete: boolean; elements: number; skippedSourceCount: number };
    };
    expect(output.status).toBe('ok');
    expect(output.data).toMatchObject({
      complete: true,
      elements: nodeCount + 1,
      skippedSourceCount: 0,
    });
    expect(output.artifacts).toHaveLength(1);
    expect(output.artifacts[0]?.name).toMatch(/\.chunks\.json$/u);
    const indexResource = await client.readResource({ uri: output.artifacts[0]!.uri });
    const indexContent = indexResource.contents[0];
    const index = JSON.parse(
      indexContent !== undefined && 'text' in indexContent ? indexContent.text : '',
    ) as ChunkedArtifactIndex;
    expect(index.original.size).toBeGreaterThan(configuration.artifactMaxSingleBytes);
    expect(index.chunks.length).toBeGreaterThan(1);
    const chunks: Buffer[] = [];
    for (const chunk of index.chunks) {
      expect(chunk.length).toBeLessThanOrEqual(configuration.artifactMaxSingleBytes);
      const resource = await client.readResource({ uri: chunk.uri });
      const content = resource.contents[0];
      chunks.push(
        Buffer.from(content !== undefined && 'blob' in content ? content.blob : '', 'base64'),
      );
    }
    const graphArtifact = JSON.parse(Buffer.concat(chunks).toString('utf8')) as {
      graph: { elements: Array<{ name: string; rawSource: string }> };
    };
    expect(graphArtifact.graph.elements).toHaveLength(nodeCount + 1);
    expect(
      graphArtifact.graph.elements.some(
        ({ name, rawSource }) =>
          name === `generated_icon_${nodeCount - 1}` &&
          rawSource.includes(`unknown_${nodeCount - 1}`) &&
          rawSource.includes(retainedMarker),
      ),
    ).toBe(true);
  });
  async function imageResourceClient(): Promise<{
    client: Client;
    engine: CoreEngine;
    putPng: (name: string, size: number) => Promise<{ uri: string; sha256: string }>;
  }> {
    const root = await mkdtemp(path.join(os.tmpdir(), 'hoi4-agent-resource-png-'));
    const mod = path.join(root, 'mod');
    const artifactRoot = path.join(root, 'artifacts');
    await Promise.all([mkdir(mod), mkdir(artifactRoot)]);
    const configuration = serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'server-state'),
      storageRoots: [artifactRoot],
      workspaces: [{ id: 'png', name: 'Png', root: mod, artifactRoot }],
    });
    const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
    const workspace = engine.resolver.get('png');
    const server = createMcpServer(engine);
    const client = new Client({ name: 'artifact-png-test', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    await server.connect(serverTransport as unknown as Transport);
    await client.connect(clientTransport as unknown as Transport);
    cleanup.push(
      async () => client.close(),
      async () => server.close(),
      async () => rm(root, { recursive: true, force: true }),
    );
    const putPng = async (name: string, size: number) => {
      const bytes = Buffer.alloc(size, 0x5a);
      Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).copy(bytes);
      return engine.artifacts.put(workspace, name, 'image/png', bytes, {
        kind: 'test',
        toolVersion: 'test',
        schemaVersion: 'test.v1',
        sourceHashes: {},
      });
    };
    return { client, engine, putPng };
  }

  it('serves a render PNG over the chunk size whole, never cut at 1 MiB', async () => {
    const { client, putPng } = await imageResourceClient();
    const size = resourceChunkBytes * 3 + 1_234;
    const artifact = await putPng('render-large.png', size);
    const resource = await client.readResource({ uri: artifact.uri });
    const content = resource.contents[0];
    expect(content !== undefined && 'blob' in content).toBe(true);
    const bytes = Buffer.from(
      content !== undefined && 'blob' in content ? content.blob : '',
      'base64',
    );
    expect(bytes).toHaveLength(size);
    expect(sha256Bytes(bytes)).toBe(artifact.sha256);
    expect(byteRangeMetadata(content)).toMatchObject({
      totalSize: size,
      returnedRange: { offset: 0, length: size, endExclusive: size },
      complete: true,
      continuationUri: null,
    });
  });

  it('never presents a PNG above the whole-image limit as complete', async () => {
    const { client, putPng } = await imageResourceClient();
    const size = artifactImageWholeReadLimit + 4_096;
    const artifact = await putPng('render-huge.png', size);
    const resource = await client.readResource({ uri: artifact.uri });
    const content = resource.contents[0];
    const bytes = Buffer.from(
      content !== undefined && 'blob' in content ? content.blob : '',
      'base64',
    );
    expect(bytes).toHaveLength(resourceChunkBytes);
    const metadata = byteRangeMetadata(content);
    expect(metadata.complete).toBe(false);
    expect(metadata.totalSize).toBe(size);
    expect(metadata.continuationUri).not.toBeNull();
    // An explicit range is still honoured on a smaller image.
    const second = await client.readResource({ uri: metadata.continuationUri! });
    expect(byteRangeMetadata(second.contents[0]).returnedRange.offset).toBe(resourceChunkBytes);
  }, 60_000);

  it('says in the tool result that a large artifact is read in chunks', () => {
    const notice = (mimeType: string, size: number | undefined) =>
      artifactPartialReadNotice({ mimeType, ...(size === undefined ? {} : { size }) });
    expect(notice('application/json', resourceChunkBytes)).toBeUndefined();
    expect(notice('application/json', undefined)).toBeUndefined();
    expect(notice('image/png', resourceChunkBytes * 5)).toBeUndefined();
    expect(notice('image/png', artifactImageWholeReadLimit + 1)).toContain('Read all 17 chunks');
    expect(notice('application/json', resourceChunkBytes * 2 + 1)).toContain(
      `${resourceChunkBytes * 2 + 1} bytes in total`,
    );
    expect(notice('application/json', resourceChunkBytes * 2 + 1)).toContain('3 chunks');
    const link = {
      uri: 'hoi4-agent://workspace/w/artifact/a/b/graph.json',
      name: 'graph.json',
      mimeType: 'application/json',
      size: resourceChunkBytes * 4,
      description: 'Complete graph.',
    };
    const wire = toolResult({ ...emptyServiceResult('fixture', {}), artifacts: [link] });
    const resourceLink = wire.content.find((entry) => entry.type === 'resource_link');
    expect(resourceLink).toMatchObject({
      description: expect.stringContaining('Complete graph. Partial read: 4194304 bytes'),
    });
  });
});
