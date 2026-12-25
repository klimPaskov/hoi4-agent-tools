import { cp, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import sharp from 'sharp';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { z } from 'zod/v4';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { callEngineOperation } from '../../src/hoi4_agent_tools/core/engine-operation.js';
import { toolResult } from '../../src/hoi4_agent_tools/core/operation-result.js';
import { ServiceError, type ServiceResult } from '../../src/hoi4_agent_tools/core/result.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { engineInspectMap } from '../../src/hoi4_agent_tools/map/engine-tool.js';
import { mapValidateRequest } from '../../src/hoi4_agent_tools/map/engine-validation.js';
import { planMapOperations, type MapOperation } from '../../src/hoi4_agent_tools/map/operations.js';
import { AgentNudger } from '../../src/hoi4_agent_tools/map/service.js';
import {
  inspectMap,
  previewMapRewrite,
  renderMapView,
  type MapOperationContext,
} from '../../src/hoi4_agent_tools/map/tool-operations.js';
import {
  MAP_VIEW_FIELDS,
  mapInspectRequestSchema,
  mapRenderRequestSchema,
  mapRewriteRequestSchema,
} from '../../src/hoi4_agent_tools/schemas/map-requests.js';
import { PACKAGE_VERSION } from '../../src/hoi4_agent_tools/version.js';
import { mapOperationSchema } from '../../src/hoi4_agent_tools/schemas/map.js';
import { generatedWorld, removeTerritoryWorkspaces } from '../helpers/map-territory-world.js';

/**
 * The comparison of the TypeScript map tools with the engine operations: the same call on both
 * sides, every difference of the answer and of each artifact, pictures by decoded pixels. Every
 * case prints `PARITY <tool> <case> equal` or the number of differences with the first 40, and
 * the time of both sides. The test fails once, at the end.
 *
 * Not compared: artifact URIs, sizes and hashes (the two PNG encoders write different bytes of
 * the same pixels; the contents are compared instead) and absolute paths.
 */

const fixtureRoots = path.join(
  path.dirname(fileURLToPath(import.meta.url)),
  '..',
  '..',
  'fixtures',
  'map',
  'roots',
);
const SHOWN = 40;
const ARTIFACT_MAX_BYTES = 128 * 1024 * 1024;

let core: CoreEngine;
let nudger: AgentNudger;
let root = '';
let operations: ReadonlySet<string> = new Set();

/** A copy of the synthetic fixture workspace without the files `drop` names. */
async function fixtureCopy(name: string, drop: readonly string[] = []) {
  const target = path.join(root, name);
  await cp(fixtureRoots, target, { recursive: true });
  for (const relative of drop)
    for (const layer of ['game', 'dependency', 'mod'])
      await rm(path.join(target, layer, relative), { recursive: true, force: true });
  return {
    id: name,
    name,
    root: path.join(target, 'mod'),
    gameRoot: path.join(target, 'game'),
    dependencyRoots: [path.join(target, 'dependency')],
    artifactRoot: path.join(root, 'storage', name, 'artifacts'),
    cacheRoot: path.join(root, 'storage', name, 'cache'),
  };
}

beforeAll(async () => {
  root = await mkdtemp(path.join(tmpdir(), 'hoi4-map-parity-'));
  const empty = path.join(root, 'empty', 'mod');
  await mkdir(empty, { recursive: true });
  await writeFile(path.join(empty, 'descriptor.mod'), 'name="Empty"\n');
  const world = await generatedWorld();
  const workspaces = [
    await fixtureCopy('fixture'),
    await fixtureCopy('no-bitmap', ['map/provinces.bmp']),
    await fixtureCopy('no-states', ['history/states']),
    ...[
      { id: 'world', root: world.workspace.root },
      { id: 'empty', root: empty },
    ].map(({ id, root: mod }) => ({
      id,
      name: id,
      root: mod,
      artifactRoot: path.join(root, 'storage', id, 'artifacts'),
      cacheRoot: path.join(root, 'storage', id, 'cache'),
    })),
  ];
  core = new CoreEngine(
    await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(root, 'state'),
        storageRoots: [path.join(root, 'storage')],
        workspaces,
      }),
    ),
  );
  await core.initialize();
  nudger = new AgentNudger(core);
  try {
    const hello = await callEngineOperation({
      op: 'hello',
      result: z.looseObject({ ops: z.array(z.string()) }),
    });
    operations = new Set(hello.result.ops);
  } catch (error) {
    process.stdout.write(`PARITY no engine: ${String(error)}\n`);
  }
});

afterAll(async () => {
  await removeTerritoryWorkspaces();
  if (root !== '') await rm(root, { recursive: true, force: true });
});

interface Picture {
  width: number;
  height: number;
  pixels: Buffer;
}

async function picture(bytes: Buffer): Promise<Picture> {
  const { data, info } = await sharp(bytes).ensureAlpha().raw().toBuffer({
    resolveWithObject: true,
  });
  return { width: info.width, height: info.height, pixels: data };
}

/** A page with its embedded pictures taken out, so they compare as pixels. */
async function page(text: string): Promise<{ text: string; pictures: Picture[] }> {
  const pictures: Picture[] = [];
  const data = /(data:image\/png;base64,|['"])(iVBORw0KGgo[A-Za-z0-9+/=]+)/gu;
  for (const match of text.matchAll(data))
    pictures.push(await picture(Buffer.from(match[2]!, 'base64')));
  return { text: text.replace(data, '$1<picture>'), pictures };
}

/** The answer of one side with everything it links, ready to compare. */
async function observed(
  workspaceId: string,
  call: () => Promise<ServiceResult<unknown>>,
): Promise<unknown> {
  let result: ServiceResult<unknown>;
  try {
    result = await call();
  } catch (error) {
    if (!(error instanceof ServiceError))
      return { threw: error instanceof Error ? error.message : String(error) };
    return {
      refused: error.code,
      message: error.message,
      details: JSON.parse(JSON.stringify(error.details)) as unknown,
    };
  }
  const artifacts: Record<string, unknown> = {};
  for (const artifact of result.artifacts) {
    const { uri, size: _size, sha256: _sha256, ...link } = artifact;
    const stored = await core.artifacts.readLogical(core.resolver.get(workspaceId), uri, {
      mimeType: artifact.mimeType,
      maxBytes: ARTIFACT_MAX_BYTES,
      maxChunks: 4_096,
    });
    const content =
      artifact.mimeType === 'application/json'
        ? (JSON.parse(stored.bytes.toString('utf8')) as unknown)
        : artifact.mimeType === 'image/png'
          ? await picture(stored.bytes)
          : await page(stored.bytes.toString('utf8'));
    artifacts[artifact.name] = { link, content };
  }
  const images: Picture[] = [];
  for (const block of toolResult(result).content)
    if (block.type === 'image') images.push(await picture(Buffer.from(block.data, 'base64')));
  const answer = JSON.parse(JSON.stringify(result)) as Record<string, unknown>;
  // Compared through the contents; the order of the names is part of the answer.
  answer.artifacts = result.artifacts.map(({ name }) => name);
  const resultData = answer.data as { hashes?: unknown } | undefined;
  if (resultData !== undefined) delete resultData.hashes;
  return { answer, images, artifacts };
}

function isPicture(value: unknown): value is Picture {
  return (
    typeof value === 'object' &&
    value !== null &&
    'pixels' in value &&
    Buffer.isBuffer(value.pixels)
  );
}

function shown(value: unknown): string {
  const text = value === undefined ? 'absent' : JSON.stringify(value);
  return text.length > 160 ? `${text.slice(0, 160)}...` : text;
}

function differences(left: unknown, right: unknown, at: string, found: string[]): void {
  if (Object.is(left, right)) return;
  if (isPicture(left) && isPicture(right)) {
    if (left.width !== right.width || left.height !== right.height) {
      found.push(
        `${at}: picture ${left.width}x${left.height} | ${right.width}x${right.height} pixels`,
      );
      return;
    }
    let count = 0;
    for (let offset = 0; offset < left.pixels.length; offset += 4)
      if (left.pixels.readUInt32LE(offset) !== right.pixels.readUInt32LE(offset)) count += 1;
    if (count > 0) found.push(`${at}: ${count} different pixels`);
    return;
  }
  if (
    typeof left !== 'object' ||
    typeof right !== 'object' ||
    left === null ||
    right === null ||
    Array.isArray(left) !== Array.isArray(right)
  ) {
    found.push(`${at}: ${shown(left)} | ${shown(right)}`);
    return;
  }
  const before = left as Record<string, unknown>;
  const after = right as Record<string, unknown>;
  for (const key of new Set([...Object.keys(before), ...Object.keys(after)]))
    differences(before[key], after[key], `${at}.${key}`, found);
}

const context = (workspaceId: string): MapOperationContext => ({
  workspaceId,
  progress: () => Promise.resolve(),
});

interface Case {
  name: string;
  workspace?: string;
  args: Record<string, unknown>;
}

const LAYERS = [
  'province',
  'state',
  'strategic-region',
  'terrain',
  'continent',
  'owner',
  'controller',
  'cores',
  'claims',
  'coast',
  'look',
];
const OVERLAYS = [
  'coastlines',
  'ports',
  'victory-points',
  'resources',
  'state-buildings',
  'province-buildings',
  'supply-nodes',
  'railways',
  'adjacencies',
  'building-positions',
  'unit-positions',
  'weather-positions',
  'border-quality',
];

const inspectCases: Case[] = [
  { name: 'full', args: {} },
  { name: 'full-without-overview', args: { includeOverview: false } },
  { name: 'query', args: { query: 'berlin', queryLimit: 5 } },
  { name: 'query-empty', args: { query: '' } },
  {
    name: 'coordinates',
    args: {
      coordinates: [
        { kind: 'pixel', x: 10, y: 10 },
        { kind: 'map', x: 20.5, z: 245 },
        { kind: 'pixel', x: 9_999, y: 9_999 },
      ],
    },
  },
  { name: 'selected', args: { provinceIds: [2, 1, 99], stateIds: [5, 1], regionIds: [2] } },
  {
    name: 'lookup',
    args: {
      lookupOnly: true,
      query: 'a',
      provinceIds: [1],
      stateIds: [1],
      regionIds: [1],
      coordinates: [{ kind: 'pixel', x: 200, y: 200 }],
    },
  },
  { name: 'lookup-bare', args: { lookupOnly: true } },
  {
    name: 'allocations',
    args: {
      allocationRequests: [
        { kind: 'state' },
        { kind: 'state', requestedId: 9 },
        { kind: 'province' },
        { kind: 'province', requestedId: 9, requestedColor: { r: 9, g: 8, b: 7 } },
      ],
    },
  },
  { name: 'references', args: { references: true } },
  { name: 'quality', args: { quality: true } },
  { name: 'lands', args: { lands: true } },
  { name: 'everything', args: { references: true, quality: true, lands: true } },
  { name: 'world-full', workspace: 'world', args: {} },
  { name: 'world-references', workspace: 'world', args: { references: true } },
  { name: 'world-quality', workspace: 'world', args: { quality: true } },
  {
    name: 'world-quality-owner',
    workspace: 'world',
    args: { quality: true, qualityScope: { owners: ['AAA'] } },
  },
  {
    name: 'world-quality-states-box',
    workspace: 'world',
    args: {
      quality: true,
      qualityScope: { stateIds: [1, 2, 3], box: { x: 0, y: 0, width: 400, height: 400 } },
    },
  },
  { name: 'world-lands', workspace: 'world', args: { lands: true } },
  {
    name: 'world-lands-options',
    workspace: 'world',
    args: { lands: true, landOptions: { minProvinces: 2, riverMajorIndex: 6 } },
  },
  ...LAYERS.map((layer) => ({ name: `layer-${layer}`, args: { layer } })),
  ...LAYERS.map((layer) => ({
    name: `world-layer-${layer}`,
    workspace: 'world',
    args: { layer },
  })),
  ...OVERLAYS.map((overlay) => ({
    name: `overlay-${overlay}`,
    args: { layer: 'state', overlays: [overlay] },
  })),
  {
    name: 'world-overlay-border-quality',
    workspace: 'world',
    args: { overlays: ['border-quality'] },
  },
  { name: 'all-overlays', args: { overlays: OVERLAYS.slice(0, 12) } },
  { name: 'scale', args: { scale: 3 } },
  { name: 'tile', args: { tile: { x: 8, y: 8, width: 100, height: 60 }, scale: 2 } },
  { name: 'area-provinces', args: { area: { provinceIds: [1] } } },
  { name: 'area-states', args: { area: { stateIds: [1], padding: 0 } } },
  { name: 'area-regions', args: { area: { regionIds: [1] } } },
  {
    name: 'look-political',
    args: { layer: 'look', look: { mode: 'political', width: 512, snow: 0.5 } },
  },
  {
    name: 'look-tile',
    args: { layer: 'look', tile: { x: 0, y: 0, width: 128, height: 96 }, look: { width: 640 } },
  },
  // One call for each refusal the fixtures can reach.
  { name: 'refused-unknown-ids', args: { stateIds: [77], provinceIds: [88], regionIds: [99] } },
  {
    name: 'refused-lookup-allocation',
    args: { lookupOnly: true, allocationRequests: [{ kind: 'state' }] },
  },
  {
    name: 'refused-taken-state-id',
    args: { allocationRequests: [{ kind: 'state', requestedId: 1 }] },
  },
  {
    name: 'refused-taken-colour',
    args: { allocationRequests: [{ kind: 'province', requestedColor: { r: 10, g: 0, b: 0 } }] },
  },
  { name: 'refused-area-state', args: { area: { stateIds: [77] } } },
  { name: 'refused-area-region', args: { area: { regionIds: [77] } } },
  { name: 'refused-area-province', args: { area: { provinceIds: [77] } } },
  { name: 'refused-tile-outside', args: { tile: { x: 200, y: 200, width: 100, height: 100 } } },
  { name: 'refused-raster-missing', workspace: 'empty', args: { layer: 'state' } },
  { name: 'refused-look-raster-missing', workspace: 'empty', args: { layer: 'look' } },
  { name: 'refused-bitmap-missing', workspace: 'no-bitmap', args: { provinceIds: [1] } },
  {
    name: 'refused-look-too-large',
    args: { layer: 'look', tile: { x: 0, y: 0, width: 1, height: 256 }, look: { width: 4_096 } },
  },
  {
    name: 'refused-look-no-owners',
    workspace: 'no-states',
    args: { layer: 'look', look: { mode: 'political' } },
  },
  { name: 'no-bitmap', workspace: 'no-bitmap', args: {} },
  { name: 'no-bitmap-quality-lands', workspace: 'no-bitmap', args: { quality: true, lands: true } },
];

/** Previews of the operations the engine ports; they report "not built" until it has them. */
const rewriteCases: Case[] = [
  {
    name: 'update_state',
    args: {
      operations: [
        { id: 'a', kind: 'update_state', stateId: 1, changes: { manpower: 1234, owner: 'DDD' } },
      ],
    },
  },
  {
    name: 'add_supply_node',
    args: { operations: [{ id: 'a', kind: 'add_supply_node', level: 1, provinceId: 2 }] },
  },
  {
    name: 'add_railway',
    args: { operations: [{ id: 'a', kind: 'add_railway', level: 2, provinces: [4, 2] }] },
  },
  {
    name: 'update_province_definition',
    args: {
      operations: [
        {
          id: 'a',
          kind: 'update_province_definition',
          provinceId: 4,
          changes: { color: { r: 222, g: 111, b: 33 } },
        },
      ],
    },
  },
  {
    name: 'update_entity_locator',
    args: {
      operations: [
        {
          id: 'a',
          kind: 'update_entity_locator',
          entity: 'synthetic_map_entity',
          name: 'synthetic_map_locator',
          position: [4, 5, 6],
        },
      ],
    },
  },
  {
    name: 'refused-unknown-state',
    args: {
      operations: [{ id: 'a', kind: 'update_state', stateId: 77, changes: { manpower: 1 } }],
    },
  },
];

const statePolicy = {
  manpower: { method: 'exact', source: 700, destination: 300 },
  resources: { method: 'exact', source: { steel: 7 }, destination: { steel: 3 } },
  stateBuildings: {
    method: 'exact',
    source: { infrastructure: 2 },
    destination: { infrastructure: 1 },
  },
  owner: { method: 'exact', source: 'AAA', destination: 'DDD' },
  controller: { method: 'exact', source: null, destination: 'DDD' },
  cores: { method: 'exact', source: ['AAA'], destination: ['DDD'] },
  claims: { method: 'exact', source: [], destination: ['EEE'] },
  victoryPoints: 'follow-province',
  provinceBuildings: 'follow-province',
  ports: 'follow-province',
  supplyNodes: 'follow-province',
  railways: 'follow-province',
  positions: 'follow-province',
};
const followProvince = {
  provinceBuildings: 'follow-province',
  victoryPoints: 'follow-province',
  ports: 'follow-province',
  supplyNodes: 'follow-province',
  railways: 'follow-province',
  positions: 'follow-province',
  strategicRegion: 'require-same',
};
const mergeStatePolicy = {
  ...followProvince,
  stateValues: 'sum-into-target',
  ownership: 'retain-target',
  controller: 'retain-target',
  cores: 'union',
  claims: 'union',
};
const mergeProvincePolicy = {
  membership: 'require-same',
  victoryPoints: 'sum-into-target',
  provinceBuildings: 'sum-into-target',
  references: 'remap-to-target-and-deduplicate',
};
const rectangle = { kind: 'rectangle', origin: { x: 80, y: 64 }, width: 16, height: 128 };

/**
 * The plan of every operation the engine ports, and one refused operation for each refusal the
 * fixture reaches. A refusal is a blocker of the plan, so both sides answer it as data.
 */
const planCases: { name: string; operations: Record<string, unknown>[] }[] = [
  ...(
    [
      ['update_state', { stateId: 1, changes: { manpower: 1234, owner: 'DDD' } }],
      ['refused-state-not-found', { kind: 'update_state', stateId: 77, changes: { manpower: 1 } }],
      [
        'create_state',
        {
          sourceStateId: 1,
          stateId: 3,
          provinceIds: [4],
          name: 'STATE_3',
          localisation: { method: 'existing', language: 'l_english' },
          distribution: statePolicy,
        },
      ],
      [
        'refused-state-name-required',
        {
          kind: 'create_state',
          sourceStateId: 1,
          stateId: 3,
          provinceIds: [4],
          distribution: statePolicy,
        },
      ],
      [
        'move_state_provinces',
        {
          sourceStateId: 1,
          targetStateId: 2,
          provinceIds: [4],
          distribution: {
            ...followProvince,
            stateValues: 'retain-in-current-states',
            ownership: 'retain-in-current-states',
          },
        },
      ],
      ['merge_states', { sourceStateIds: [2], targetStateId: 1, distribution: mergeStatePolicy }],
      [
        'move_region_provinces',
        {
          sourceRegionId: 1,
          targetRegionId: 2,
          provinceIds: [2],
          distribution: 'move-membership',
        },
      ],
      ['add_supply_node', { level: 1, provinceId: 2 }],
      ['remove_supply_node', { provinceId: 1 }],
      ['refused-supply-node-not-found', { kind: 'remove_supply_node', provinceId: 4 }],
      ['add_railway', { level: 2, provinces: [4, 2] }],
      ['remove_railway', { index: 0 }],
      ['refused-railway-not-found', { kind: 'remove_railway', index: 9 }],
      [
        'update_entity_locator',
        {
          entity: 'synthetic_map_entity',
          name: 'synthetic_map_locator',
          position: [4, 5, 6],
        },
      ],
      [
        'update_province_definition',
        { provinceId: 4, changes: { color: { r: 222, g: 111, b: 33 }, terrain: 'hills' } },
      ],
      [
        'refused-province-not-found',
        { kind: 'update_province_definition', provinceId: 77, changes: { terrain: 'hills' } },
      ],
      [
        'refused-province-color-duplicate',
        {
          kind: 'update_province_definition',
          provinceId: 4,
          changes: { color: { r: 10, g: 0, b: 0 } },
        },
      ],
      [
        'refused-type-distribution-required',
        {
          kind: 'update_province_definition',
          provinceId: 4,
          changes: { type: 'sea', terrain: 'ocean', continent: 0 },
        },
      ],
      [
        'create_province',
        { sourceProvinceId: 4, geometry: rectangle, distribution: 'inherit-source' },
      ],
      [
        'refused-geometry-outside-source',
        {
          kind: 'create_province',
          sourceProvinceId: 1,
          geometry: rectangle,
          distribution: 'inherit-source',
        },
      ],
      [
        'merge_provinces',
        { sourceProvinceIds: [4], targetProvinceId: 1, distribution: mergeProvincePolicy },
      ],
      [
        'remove_province',
        { provinceId: 4, mergeIntoProvinceId: 1, distribution: mergeProvincePolicy },
      ],
      [
        'refused-province-type-mismatch',
        {
          kind: 'merge_provinces',
          sourceProvinceIds: [3],
          targetProvinceId: 1,
          distribution: mergeProvincePolicy,
        },
      ],
      ['renumber_map_entity', { entity: 'province', fromId: 4, toId: 1 }],
      [
        'refused-entity-id-unchanged',
        { kind: 'renumber_map_entity', entity: 'province', fromId: 4, toId: 4 },
      ],
      [
        'remap_map_references',
        { entity: 'state', mapping: [{ from: 1, to: 2 }], readOnlySources: 'override' },
      ],
      [
        'refused-normal-adjacency-exists',
        {
          kind: 'add_normal_adjacency',
          from: 1,
          to: 4,
          pixelTransfers: [{ x: 0, y: 0, sourceProvinceId: 1, targetProvinceId: 4 }],
        },
      ],
      ['rebuild_supply', {}],
      ['regenerate_map_positions', {}],
    ] as [string, Record<string, unknown>][]
  ).map(([name, fields]) => ({ name, operations: [{ id: 'a', kind: name, ...fields }] })),
  {
    name: 'refused-duplicate-operation-id',
    operations: [
      { id: 'a', kind: 'add_supply_node', level: 1, provinceId: 2 },
      { id: 'a', kind: 'add_supply_node', level: 1, provinceId: 2 },
    ],
  },
];

interface PlanFile {
  relativePath: string;
  mediaType: string;
  operationIds: string[];
  content: Uint8Array | null;
}

/** The parts of a plan both sides answer. */
function comparablePlan(changes: readonly PlanFile[]) {
  return changes.map(({ relativePath, mediaType, operationIds, content }) => ({
    relativePath,
    mediaType,
    operationIds,
    sha256: content === null ? null : sha256Bytes(content),
    size: content === null ? null : content.length,
    text:
      content !== null && mediaType.startsWith('text/')
        ? Buffer.from(content).toString('utf8')
        : null,
  }));
}

/** Compares the plans of one case on the scanned fixture and returns whether they are equal. */
async function comparePlan(entry: (typeof planCases)[number]): Promise<boolean> {
  const found: string[] = [];
  let times = '';
  try {
    const { index } = await nudger.scan('fixture', undefined, undefined, true);
    const operations = entry.operations.map(
      (operation) => mapOperationSchema.parse(operation) as MapOperation,
    );
    const [plan, typeScriptMs] = await timed(() =>
      Promise.resolve().then(() => planMapOperations(index, operations)),
    );
    const { body, payload } = mapValidateRequest(index);
    const [answer, engineMs] = await timed(() =>
      callEngineOperation({
        op: 'map.plan_operations',
        body: { files: body.files, sourceRoots: body.sourceRoots, operations },
        payload,
        result: z.looseObject({ format: z.literal('json') }),
      }),
    );
    times = `TypeScript ${typeScriptMs} ms, engine ${engineMs} ms`;
    differences(
      JSON.parse(
        JSON.stringify({
          changes: comparablePlan(plan.changes as PlanFile[]),
          diagnostics: plan.diagnostics,
          blockers: plan.blockers,
          allocations: plan.allocations,
          expectedChangedBounds: plan.expectedChangedBounds ?? null,
        }),
      ) as unknown,
      JSON.parse(answer.payload.toString('utf8')) as unknown,
      '$',
      found,
    );
  } catch (error) {
    found.push(`comparison failed: ${error instanceof Error ? error.message : String(error)}`);
  }
  report('hoi4.map_rewrite', `plan-${entry.name}`, times, found);
  return found.length === 0;
}

function typeScriptInspect(workspaceId: string, args: Record<string, unknown>) {
  const input = mapInspectRequestSchema.parse({ workspaceId, ...args });
  if (!MAP_VIEW_FIELDS.some((field) => input[field] !== undefined))
    return inspectMap(core, nudger, input, context(workspaceId));
  return renderMapView(
    nudger,
    mapRenderRequestSchema.parse({
      workspaceId,
      ...Object.fromEntries(
        MAP_VIEW_FIELDS.flatMap((field) =>
          input[field] === undefined ? [] : [[field, input[field]]],
        ),
      ),
    }),
    context(workspaceId),
  );
}

/** The rewrite preview of the engine, called as the inspect adapter calls its operation. */
async function engineRewrite(workspaceId: string, args: Record<string, unknown>) {
  const config = core.resolver.config();
  const answer = await callEngineOperation({
    op: 'tool.map_rewrite',
    body: {
      arguments: args,
      workspace: JSON.parse(JSON.stringify(core.resolver.get(workspaceId))) as unknown,
      toolVersion: PACKAGE_VERSION,
      scanLimits: {
        maxFiles: config.scanMaxFiles,
        maxBytes: config.scanMaxBytes,
        maxFileBytes: config.scanMaxFileBytes,
      },
      artifactLimits: {
        maxBytes: config.artifactMaxBytes,
        maxEntries: config.artifactMaxEntries,
        maxSingleBytes: config.artifactMaxSingleBytes,
      },
    },
    result: z.looseObject({ status: z.string() }),
  });
  return answer.result as unknown as ServiceResult<unknown>;
}

function report(tool: string, name: string, times: string, found: readonly string[]): void {
  const verdict = found.length === 0 ? 'equal' : `${found.length} differences`;
  process.stdout.write(
    [`PARITY ${tool} ${name} ${verdict} (${times})`, ...found.slice(0, SHOWN)].join('\n  ') + '\n',
  );
}

async function timed<T>(call: () => Promise<T>): Promise<[T, number]> {
  const start = performance.now();
  const value = await call();
  return [value, Math.round(performance.now() - start)];
}

/** Compares one case and returns whether it is equal. */
async function compare(
  tool: string,
  entry: Case,
  typeScript: () => Promise<ServiceResult<unknown>>,
  engine: () => Promise<ServiceResult<unknown>>,
): Promise<boolean> {
  const workspace = entry.workspace ?? 'fixture';
  const found: string[] = [];
  let times = '';
  try {
    let typeScriptMs = 0;
    let engineMs = 0;
    const [left, leftTotal] = await timed(() =>
      observed(workspace, async () => {
        const [result, ms] = await timed(typeScript);
        typeScriptMs = ms;
        return result;
      }),
    );
    const [right, rightTotal] = await timed(() =>
      observed(workspace, async () => {
        const [result, ms] = await timed(engine);
        engineMs = ms;
        return result;
      }),
    );
    // A refused call ends before its timer; then the whole side is the time of the refusal.
    times = `TypeScript ${typeScriptMs || leftTotal} ms, engine ${engineMs || rightTotal} ms`;
    differences(left, right, '$', found);
  } catch (error) {
    found.push(`comparison failed: ${error instanceof Error ? error.message : String(error)}`);
  }
  report(tool, entry.name, times, found);
  return found.length === 0;
}

describe('map tools: TypeScript and engine', () => {
  it('answers every case the same', async () => {
    const failed: string[] = [];
    for (const entry of inspectCases) {
      const workspace = entry.workspace ?? 'fixture';
      if (!operations.has('tool.map_inspect')) {
        process.stdout.write(`PARITY hoi4.map_inspect ${entry.name} not built\n`);
        failed.push(`hoi4.map_inspect ${entry.name}`);
        continue;
      }
      const equal = await compare(
        'hoi4.map_inspect',
        entry,
        () => typeScriptInspect(workspace, entry.args),
        () =>
          engineInspectMap(
            core,
            mapInspectRequestSchema.parse({ workspaceId: workspace, ...entry.args }),
            context(workspace),
          ),
      );
      if (!equal) failed.push(`hoi4.map_inspect ${entry.name}`);
    }
    for (const entry of planCases) {
      if (!operations.has('map.plan_operations')) {
        process.stdout.write(`PARITY hoi4.map_rewrite plan-${entry.name} not built\n`);
        failed.push(`hoi4.map_rewrite plan-${entry.name}`);
      } else if (!(await comparePlan(entry))) failed.push(`hoi4.map_rewrite plan-${entry.name}`);
    }
    for (const entry of rewriteCases) {
      const workspace = entry.workspace ?? 'fixture';
      if (!operations.has('tool.map_rewrite')) {
        process.stdout.write(`PARITY hoi4.map_rewrite ${entry.name} not built\n`);
        continue;
      }
      const input = mapRewriteRequestSchema.parse({
        workspaceId: workspace,
        preview: true,
        ...entry.args,
      });
      const { workspaceId: _workspaceId, ...args } = input;
      const equal = await compare(
        'hoi4.map_rewrite',
        entry,
        () => previewMapRewrite(nudger, input, context(workspace)),
        () => engineRewrite(workspace, args),
      );
      if (!equal) failed.push(`hoi4.map_rewrite ${entry.name}`);
    }
    expect(failed).toEqual([]);
  }, 1_800_000);
});
