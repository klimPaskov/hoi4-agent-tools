/**
 * Writes `engine/crates/server/fixtures/node-surface.json`: the MCP surface of the Node server
 * that the Rust server must serve byte for byte (ADR 0089 step 8, packet at5-server).
 *
 * - `initialize`: server info, capabilities and the instructions for each profile selection.
 * - `tools`: `tools/list` with every profile, as the Node server sends it (slimmed).
 * - `prompts`, `resources`, `resourceTemplates`: the other lists.
 * - `schemas`: the runtime input schema of every tool as a node table of its zod definition, so
 *   the Rust server validates with the same rules, messages and defaults (`validate.rs`).
 * - `examples`: the working call each invalid-arguments error names.
 * - `cases`: argument cases with the Node answer (parsed arguments or the INVALID_ARGUMENTS
 *   error), checked by the Rust tests.
 *
 * A development tool, run with `npx tsx scripts/export-node-surface.ts` from
 * the repository root; `--check` compares instead of writing. It runs only under Node and is not
 * part of the server (ADR 0089, tests after the transport moves).
 */
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { tmpdir } from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import type { z } from 'zod/v4';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../src/hoi4_agent_tools/mcp/server/create.js';
import { taskToolCatalog } from '../src/hoi4_agent_tools/mcp/server/task-tool-catalog.js';
import { referenceTools } from '../src/hoi4_agent_tools/mcp/tools/reference.js';
import { jobControlTools } from '../src/hoi4_agent_tools/mcp/tools/job.js';
import {
  ARGUMENT_EXAMPLES,
  invalidArgumentsError,
} from '../src/hoi4_agent_tools/mcp/server/argument-errors.js';
import { normalizeToolArguments } from '../src/hoi4_agent_tools/schemas/lenient-arguments.js';
import {
  DOMAIN_TOOL_NAMES,
  MUTATION_TOOL_NAMES,
} from '../src/hoi4_agent_tools/core/domain-tools.js';
import {
  continuousFocusPaletteSchema,
  focusTreePlanSchema,
} from '../src/hoi4_agent_tools/schemas/focus.js';
import {
  probabilityCompareRequestSchema,
  probabilityRenderRequestSchema,
  probabilitySequenceRequestSchema,
  probabilitySimulateRequestSchema,
  probabilitySweepRequestSchema,
} from '../src/hoi4_agent_tools/schemas/probability-requests.js';

const output = path.resolve(
  import.meta.dirname,
  '../engine/crates/server/fixtures/node-surface.json',
);

type Profile = 'core' | 'map' | 'advanced' | 'all';

async function connect(root: string, profiles: Profile[]) {
  const name = `w${profiles.join('')}`;
  await mkdir(path.join(root, name), { recursive: true });
  const config = serverConfigurationSchema.parse({
    version: 1,
    serverStateRoot: path.join(root, `state-${name}`),
    workspaces: [{ id: 'test', name: 'test', root: path.join(root, name) }],
    profiles,
  });
  const engine = new CoreEngine(await WorkspaceResolver.create(config));
  const server = createMcpServer(engine, {});
  const client = new Client({ name: 'surface-export', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  return { client, close: async () => (await client.close(), await server.close()) };
}

// ---- zod definition table -------------------------------------------------------------------

interface ZodLike {
  _zod: { def: Record<string, unknown>; innerType?: ZodLike };
}
type Node = Record<string, unknown>;

const nodes: Node[] = [];
const ids = new Map<unknown, number>();
/** Refinements and transforms the table cannot carry as data, by the id the Rust side ports. */
const functions = new Map<string, { kind: string; source: string; firstSeen: string }>();

function hashSource(source: string): string {
  return createHash('sha256').update(source).digest('hex').slice(0, 16);
}

function constantMessage(def: Record<string, unknown>): string | undefined {
  const error = def.error;
  if (typeof error !== 'function') return undefined;
  try {
    const value = (error as (issue: unknown) => unknown)({ code: 'custom', input: undefined });
    if (typeof value === 'string') return value;
    if (
      value !== null &&
      typeof value === 'object' &&
      typeof (value as { message?: unknown }).message === 'string'
    )
      return (value as { message: string }).message;
  } catch {
    return undefined;
  }
  return undefined;
}

function regexValue(pattern: unknown): { source: string; flags: string; text: string } | undefined {
  if (!(pattern instanceof RegExp)) return undefined;
  return { source: pattern.source, flags: pattern.flags, text: pattern.toString() };
}

function functionId(kind: string, fn: unknown, where: string): string {
  const source = typeof fn === 'function' ? fn.toString() : String(fn);
  const id = `${kind}:${hashSource(source)}`;
  if (!functions.has(id)) functions.set(id, { kind, source, firstSeen: where });
  return id;
}

function placeId(kind: string, where: string): string {
  const id = `${kind}@${where}`;
  if (!functions.has(id)) functions.set(id, { kind, source: '', firstSeen: where });
  return id;
}

function check(checkSchema: ZodLike, where: string): Node {
  const def = checkSchema._zod.def;
  const kind = String(def.check);
  const result: Node = { check: kind };
  for (const key of [
    'minimum',
    'maximum',
    'length',
    'size',
    'inclusive',
    'format',
    'prefix',
    'suffix',
    'includes',
    'abort',
  ])
    if (def[key] !== undefined) result[key] = def[key];
  if (def.value !== undefined) result.value = def.value;
  if (def.divisor !== undefined) result.divisor = def.divisor;
  const pattern = regexValue(def.pattern);
  if (pattern !== undefined) result.pattern = pattern;
  const message = constantMessage(def);
  if (message !== undefined) result.message = message;
  if (kind === 'custom') {
    // A refine keeps its function; a superRefine only a shared wrapper, so it is named by place.
    result.fn =
      typeof def.fn === 'function'
        ? functionId('check', def.fn, where)
        : placeId('superRefine', where);
    if (Array.isArray(def.path)) result.path = def.path;
    if (def.when !== undefined) result.when = true;
  }
  if (kind === 'overwrite') result.fn = functionId('overwrite', def.tx, where);
  return result;
}

function walk(schema: ZodLike, where: string): number {
  const known = ids.get(schema);
  if (known !== undefined) return known;
  const id = nodes.length;
  ids.set(schema, id);
  const node: Node = {};
  nodes.push(node);
  const def = schema._zod.def;
  const type = String(def.type);
  node.type = type;
  const message = constantMessage(def);
  if (message !== undefined) node.message = message;
  const checks = (def.checks as ZodLike[] | undefined) ?? [];
  if (checks.length > 0)
    node.checks = checks.map((entry, index) => check(entry, `${where}#check${index}`));
  switch (type) {
    case 'string':
      if (def.format !== undefined) node.format = def.format;
      if (regexValue(def.pattern) !== undefined && def.format !== undefined)
        node.pattern = regexValue(def.pattern);
      break;
    case 'number':
      if (def.format !== undefined) node.format = def.format;
      break;
    case 'object': {
      const shape = def.shape as Record<string, ZodLike>;
      const out: Record<string, number> = {};
      for (const key of Object.keys(shape)) out[key] = walk(shape[key]!, `${where}.${key}`);
      node.shape = out;
      node.keys = Object.keys(shape);
      if (def.catchall !== undefined) node.catchall = walk(def.catchall as ZodLike, `${where}.*`);
      break;
    }
    case 'array':
      node.element = walk(def.element as ZodLike, `${where}[]`);
      break;
    case 'tuple':
      node.items = (def.items as ZodLike[]).map((item, index) => walk(item, `${where}[${index}]`));
      if (def.rest !== undefined && def.rest !== null)
        node.rest = walk(def.rest as ZodLike, `${where}[...]`);
      break;
    case 'union':
      node.options = (def.options as ZodLike[]).map((option, index) =>
        walk(option, `${where}|${index}`),
      );
      if (def.discriminator !== undefined) node.discriminator = def.discriminator;
      if (def.unionFallback !== undefined) node.unionFallback = def.unionFallback;
      if (def.inclusive !== undefined) node.inclusive = def.inclusive;
      break;
    case 'intersection':
      node.left = walk(def.left as ZodLike, `${where}&0`);
      node.right = walk(def.right as ZodLike, `${where}&1`);
      break;
    case 'record':
      node.keyType = walk(def.keyType as ZodLike, `${where}{key}`);
      node.valueType = walk(def.valueType as ZodLike, `${where}{value}`);
      if (def.mode !== undefined) node.mode = def.mode;
      break;
    case 'enum': {
      const entries = def.entries as Record<string, unknown>;
      const numeric = Object.values(entries).filter((value) => typeof value === 'number');
      node.values = Object.entries(entries)
        .filter(([key]) => !numeric.includes(+key))
        .map(([, value]) => value);
      break;
    }
    case 'literal':
      node.values = def.values;
      break;
    case 'optional':
    case 'nullable':
    case 'readonly':
    case 'nonoptional':
      node.inner = walk(def.innerType as ZodLike, where);
      break;
    case 'default':
    case 'prefault':
      node.inner = walk(def.innerType as ZodLike, where);
      node.default = JSON.parse(JSON.stringify(def.defaultValue ?? null)) as unknown;
      if (def.defaultValue === undefined) node.defaultUndefined = true;
      break;
    case 'catch':
      node.inner = walk(def.innerType as ZodLike, where);
      node.fn = functionId('catch', def.catchValue, where);
      break;
    case 'pipe':
      node.in = walk(def.in as ZodLike, `${where}>in`);
      node.out = walk(def.out as ZodLike, `${where}>out`);
      break;
    case 'transform':
      node.fn = functionId('transform', def.transform, where);
      break;
    case 'lazy':
      node.inner = walk((def.getter as () => ZodLike)(), where);
      break;
    case 'custom':
      node.fn = functionId('custom', def.fn, where);
      break;
    case 'boolean':
    case 'null':
    case 'undefined':
    case 'unknown':
    case 'any':
    case 'never':
    case 'void':
      break;
    default:
      throw new Error(`Unsupported zod type ${type} at ${where}`);
  }
  return id;
}

// ---- argument cases ------------------------------------------------------------------------

interface Case {
  tool: string;
  arguments: unknown;
  answer: Record<string, unknown>;
}

function nodeAnswer(name: string, schema: z.ZodType, args: unknown): Record<string, unknown> {
  const normalized = normalizeToolArguments(name, args);
  const parsed = schema.safeParse(normalized ?? {});
  if (parsed.success) return { ok: JSON.parse(JSON.stringify(parsed.data)) as unknown };
  const error = invalidArgumentsError(name, parsed.error, schema);
  return { code: error.code, message: error.message, details: error.details };
}

/** Wrong values for one field: other types, out-of-range sizes and unknown members. */
function wrongValues(value: unknown): unknown[] {
  const wrong: unknown[] = [null, true, 12345, 'not-valid', [], {}, -1, 1.5, 'x'.repeat(5000)];
  if (Array.isArray(value)) {
    const list = value as unknown[];
    wrong.push(
      [...list, ...list, ...list].slice(0, 200),
      list.map(() => 7),
    );
    wrong.push(Array.from({ length: 300 }, () => list[0] ?? 1));
  }
  if (typeof value === 'string') wrong.push('', value.toUpperCase(), `${value}!`, '../x');
  if (typeof value === 'number') wrong.push(value + 0.5, 1e12, -value - 1, 0);
  return wrong;
}

function* mutations(value: unknown, depth = 0): Generator {
  if (depth > 3 || value === null || typeof value !== 'object') return;
  if (Array.isArray(value)) {
    const list = value as unknown[];
    for (const [index, item] of list.entries()) {
      for (const changed of mutations(item, depth + 1)) {
        const copy = [...list];
        copy[index] = changed;
        yield copy;
      }
      for (const wrong of wrongValues(item).slice(0, 4)) {
        const copy = [...list];
        copy[index] = wrong;
        yield copy;
      }
    }
    return;
  }
  const object = value as Record<string, unknown>;
  yield { ...object, unexpectedField: 1 };
  for (const key of Object.keys(object)) {
    const { [key]: _removed, ...without } = object;
    yield without;
    for (const wrong of wrongValues(object[key])) yield { ...object, [key]: wrong };
    for (const changed of mutations(object[key], depth + 1)) yield { ...object, [key]: changed };
  }
}

function examplesOf(text: string | undefined): unknown[] {
  if (text === undefined) return [];
  return text.split(' or ').flatMap((part) => {
    try {
      return [JSON.parse(part) as unknown];
    } catch {
      return [];
    }
  });
}

/** Field values from the schema itself: every enum member and literal, so each branch runs. */
function shapeSamples(schema: ZodLike, depth = 0): Record<string, unknown>[] {
  if (depth > 2) return [];
  const def = schema._zod.def;
  if (
    ['optional', 'nullable', 'default', 'prefault', 'readonly', 'catch', 'nonoptional'].includes(
      String(def.type),
    )
  )
    return shapeSamples(def.innerType as ZodLike, depth + 1);
  if (def.type === 'pipe') return shapeSamples(def.out as ZodLike, depth + 1);
  if (def.type === 'union')
    return (def.options as ZodLike[]).flatMap((option) => shapeSamples(option, depth + 1));
  if (def.type !== 'object') return [];
  const shape = def.shape as Record<string, ZodLike>;
  const samples: Record<string, unknown>[] = [];
  for (const [key, field] of Object.entries(shape)) {
    for (const value of enumValues(field)) samples.push({ [key]: value });
  }
  return samples;
}

function enumValues(schema: ZodLike, depth = 0): unknown[] {
  if (depth > 4) return [];
  const def = schema._zod.def;
  if (
    ['optional', 'nullable', 'default', 'prefault', 'readonly', 'catch'].includes(String(def.type))
  )
    return enumValues(def.innerType as ZodLike, depth + 1);
  if (def.type === 'enum') return Object.values(def.entries as Record<string, unknown>);
  if (def.type === 'literal') return def.values as unknown[];
  if (def.type === 'union')
    return (def.options as ZodLike[]).flatMap((option) => enumValues(option, depth + 1));
  return [];
}

// ---- main ----------------------------------------------------------------------------------

const root = await mkdtemp(path.join(tmpdir(), 'hoi4-surface-'));
try {
  const all = await connect(root, ['all']);
  const listed = await all.client.listTools();
  const prompts = await all.client.listPrompts();
  const resources = await all.client.listResources();
  const templates = await all.client.listResourceTemplates();
  const capabilities = all.client.getServerCapabilities();
  const serverInfo = all.client.getServerVersion();
  const instructions: Record<string, string | undefined> = { all: all.client.getInstructions() };
  await all.close();
  for (const selection of [
    ['core'],
    ['map'],
    ['advanced'],
    ['core', 'map'],
    ['core', 'advanced'],
    ['map', 'advanced'],
  ] as Profile[][]) {
    const session = await connect(root, selection);
    instructions[selection.join(',')] = session.client.getInstructions();
    await session.close();
  }

  const definitions = [...taskToolCatalog, ...referenceTools, ...jobControlTools];
  const schemas: Record<string, number> = {};
  const cases: Case[] = [];
  for (const { name, inputSchema } of definitions) {
    schemas[name] = walk(inputSchema as unknown as ZodLike, name);
    const inputs: unknown[] = [{}, { unexpectedField: 1 }, [], 'text', { workspaceId: 12 }];
    for (const example of examplesOf(ARGUMENT_EXAMPLES[name])) {
      inputs.push(example);
      let count = 0;
      for (const mutated of mutations(example)) {
        inputs.push(mutated);
        if (++count >= 400) break;
      }
    }
    for (const sample of shapeSamples(inputSchema as unknown as ZodLike)) inputs.push(sample);
    const seen = new Set<string>();
    for (const input of inputs) {
      const key = JSON.stringify(input);
      if (seen.has(key)) continue;
      seen.add(key);
      cases.push({ tool: name, arguments: input, answer: nodeAnswer(name, inputSchema, input) });
    }
  }

  // Schemas a superRefine parses a value against (safeParse), named `schema:<name>`.
  const nested: Record<string, unknown> = {
    'schema:focus_plan.national': focusTreePlanSchema,
    'schema:focus_plan.continuous': continuousFocusPaletteSchema,
    'schema:probability_analyze.compare': probabilityCompareRequestSchema,
    'schema:probability_analyze.sweep': probabilitySweepRequestSchema,
    'schema:probability_analyze.simulate': probabilitySimulateRequestSchema,
    'schema:probability_analyze.sequence': probabilitySequenceRequestSchema,
    'schema:probability_analyze.render': probabilityRenderRequestSchema,
    // The configuration file of the server.
    'schema:configuration': serverConfigurationSchema,
  };
  for (const [name, schema] of Object.entries(nested))
    schemas[name] = walk(schema as ZodLike, name);

  const surface = {
    generatedBy: 'scripts/export-node-surface.ts',
    // The Rust server takes its version from package.json, so a release changes nothing here.
    initialize: {
      serverInfo: { ...serverInfo, version: 'package.json' },
      capabilities,
      instructions,
    },
    tools: listed.tools,
    prompts: prompts.prompts,
    resources: resources.resources,
    resourceTemplates: templates.resourceTemplates,
    domainTools: [...DOMAIN_TOOL_NAMES],
    mutationTools: [...MUTATION_TOOL_NAMES].sort(),
    examples: ARGUMENT_EXAMPLES,
    schemas: { roots: schemas, nodes },
    functions: Object.fromEntries(
      [...functions].map(([id, { kind, firstSeen }]) => [id, { kind, firstSeen }]),
    ),
  };
  const text = `${JSON.stringify(surface)}\n`;
  const functionSources = `${JSON.stringify(Object.fromEntries(functions), null, 2)}\n`;
  const caseText = `${JSON.stringify(cases)}\n`;
  const casesPath = path.join(path.dirname(output), 'node-argument-cases.json');
  if (process.argv.includes('--check')) {
    const current = await readFile(output, 'utf8').catch(() => '');
    const currentCases = await readFile(casesPath, 'utf8').catch(() => '');
    if (current !== text || currentCases !== caseText) {
      process.stderr.write('node-surface.json is stale. Run the export script.\n');
      process.exitCode = 1;
    } else process.stderr.write('node-surface.json matches the Node server.\n');
  } else {
    await mkdir(path.dirname(output), { recursive: true });
    await writeFile(output, text);
    await writeFile(path.join(path.dirname(output), 'node-functions.json'), functionSources);
    await writeFile(casesPath, caseText);
    process.stderr.write(
      `Wrote ${listed.tools.length} tools, ${nodes.length} schema nodes, ${functions.size} functions, ${cases.length} cases.\n`,
    );
  }
} finally {
  await rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
}
process.exit(process.exitCode ?? 0);
