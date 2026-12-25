/**
 * The three focus tools, TypeScript against Rust, on the synthetic fixtures. Each case calls the
 * TypeScript tool through an in-memory MCP client and the engine operation `tool.focus_*` with the
 * same arguments, shapes the engine answer as the server does, and collects every difference. All
 * cases run; the file fails at the end. Ignored are only times, absolute paths, versions and the
 * identifiers a run makes up.
 */
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { performance } from 'node:perf_hooks';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterAll, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { errorResult, toolResult } from '../../src/hoi4_agent_tools/core/operation-result.js';
import { sharedResidentEngine } from '../../src/hoi4_agent_tools/core/resident-engine.js';
import { ServiceError } from '../../src/hoi4_agent_tools/core/result.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { parseClausewitz } from '../../src/hoi4_agent_tools/core/source/index.js';
import {
  importContinuousFocusPalettes,
  importFocusTrees,
} from '../../src/hoi4_agent_tools/focus/importer.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';
import {
  focusInspectRequestSchema,
  focusRenderRequestSchema,
  focusRewriteRequestSchema,
} from '../../src/hoi4_agent_tools/schemas/focus-requests.js';
import { PACKAGE_VERSION } from '../../src/hoi4_agent_tools/version.js';

const repositoryRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const WORKSPACE = 'parity';
const TREE = 'synthetic_acceptance_tree';
const FILE = 'common/national_focus/synthetic_acceptance.txt';
const CONTINUOUS = 'common/continuous_focus/synthetic_acceptance.txt';
const SMALL = 'common/national_focus/parity_small.txt';
const MULTI = 'common/national_focus/parity_multi.txt';
const EMPTY = 'common/national_focus/parity_empty.txt';
const PALETTES = 'common/continuous_focus/parity_two.txt';
const SHOWN_DIFFERENCES = 40;

type Tool = 'focus_inspect' | 'focus_render' | 'focus_rewrite';

interface Case {
  tool: Tool;
  name: string;
  args: Record<string, unknown>;
  /** The refusal code the case is meant to provoke. */
  refusal?: string;
  /** Sources only this case has. */
  files?: Record<string, string>;
  /** The `plan` argument: the tree or palette as imported from a source, then edited. */
  plan?: PlanArgument;
}

interface PlanArgument {
  from: string;
  id: string;
  edit?: (plan: EditablePlan) => void;
}

interface EditableFocus {
  id: string;
  position: { mode: string; x?: number; y?: number; pinned: boolean };
  prerequisites: { groups: { focusIds: string[] }[] };
  mutuallyExclusive: string[];
  icons: { sprite: string }[];
  localisation: { titleKey: string; descriptionKey: string };
  rawPassthrough: unknown[];
  sourceLocation?: unknown;
}

interface EditablePlan {
  id: string;
  focuses: EditableFocus[];
  entryFocusIds?: string[];
  rawPassthrough: unknown[];
  provenance: { sourcePath: string; sourceHash: string; importedPlanHash: string };
}

const smallTree = (id: string, prefix: string): string => `focus_tree = {
	id = ${id}
	focus = { id = ${prefix}_root icon = GFX_synthetic_focus x = 2 y = 0 cost = 10 }
	focus = {
		id = ${prefix}_left
		icon = GFX_synthetic_focus
		prerequisite = { focus = ${prefix}_root }
		mutually_exclusive = { focus = ${prefix}_right }
		x = 0 y = 1 cost = 5
		completion_reward = { add_political_power = 10 }
	}
	focus = {
		id = ${prefix}_right
		icon = GFX_missing_sprite
		prerequisite = { focus = ${prefix}_root }
		mutually_exclusive = { focus = ${prefix}_left }
		relative_position_id = ${prefix}_root
		x = 2 y = 1 cost = 5
	}
}
`;

const inspect = (name: string, args: Record<string, unknown>, refusal?: string): Case => ({
  tool: 'focus_inspect',
  name,
  args,
  ...(refusal === undefined ? {} : { refusal }),
});
const render = (name: string, args: Record<string, unknown>, refusal?: string): Case => ({
  tool: 'focus_render',
  name,
  args: { relativePath: FILE, ...args },
  ...(refusal === undefined ? {} : { refusal }),
});
const rewrite = (
  name: string,
  args: Record<string, unknown>,
  extra: Pick<Case, 'plan' | 'refusal' | 'files'> = {},
): Case => ({
  tool: 'focus_rewrite',
  name,
  args: { relativePath: SMALL, ...args },
  ...extra,
});

const small = (edit?: (plan: EditablePlan) => void): PlanArgument => ({
  from: SMALL,
  id: 'parity_small_tree',
  ...(edit === undefined ? {} : { edit }),
});
const palette = (edit?: (plan: EditablePlan) => void): PlanArgument => ({
  from: PALETTES,
  id: 'parity_palette_a',
  ...(edit === undefined ? {} : { edit }),
});
const focusOf = (plan: EditablePlan, id: string): EditableFocus => {
  const found = plan.focuses.find((focus) => focus.id === id);
  if (found === undefined) throw new Error(`fixture focus ${id} is missing`);
  return found;
};
const moveLeft = (plan: EditablePlan) => {
  focusOf(plan, 'ps_left').position = { mode: 'fixed', x: -1, y: 1, pinned: false };
};
const addFocus = (plan: EditablePlan) => {
  const added = structuredClone(focusOf(plan, 'ps_left'));
  added.id = 'ps_new';
  added.position = { mode: 'auto', pinned: false };
  added.mutuallyExclusive = [];
  added.localisation = { titleKey: 'ps_new', descriptionKey: 'ps_new_desc' };
  delete added.sourceLocation;
  plan.focuses.push(added);
};
const removeRight = (plan: EditablePlan) => {
  plan.focuses = plan.focuses.filter((focus) => focus.id !== 'ps_right');
  focusOf(plan, 'ps_left').mutuallyExclusive = [];
};
const rename = (id: string) => (plan: EditablePlan) => {
  plan.id = id;
};
const RAW_ENTRY = { kind: 'assignment', key: 'parity_raw', order: 99, text: 'parity_raw = yes' };
const COMMENTED = 'common/national_focus/parity_commented.txt';
const SIDECAR = 'common/national_focus/parity_sidecar.txt';

const CASES: readonly Case[] = [
  inspect('all trees', {}),
  inspect('one tree by id', { treeId: TREE }),
  inspect('one file', { relativePath: FILE }),
  inspect('file and tree', { relativePath: MULTI, treeId: 'parity_multi_b' }),
  inspect('spacing', { treeId: TREE, laneSpacing: 4, nodeSpacing: 3 }),
  inspect('scenario', {
    treeId: 'parity_small_tree',
    scenario: { completedFocusIds: ['ps_root'] },
  }),
  inspect('continuous', { mode: 'continuous' }),
  inspect('continuous file', { mode: 'continuous', relativePath: PALETTES }),
  inspect('continuous palette', { mode: 'continuous', paletteId: 'parity_palette_a' }),
  inspect(
    'unknown file',
    { relativePath: 'common/national_focus/no.txt' },
    'FOCUS_SOURCE_NOT_FOUND',
  ),
  inspect('unknown tree', { treeId: 'no_tree' }, 'FOCUS_TREE_NOT_FOUND'),
  inspect('file without tree', { relativePath: EMPTY }, 'FOCUS_TREE_NOT_FOUND'),
  inspect(
    'unknown scenario focus',
    { treeId: 'parity_small_tree', scenario: { completedFocusIds: ['nobody'] } },
    'FOCUS_SCENARIO_UNKNOWN_FOCUS',
  ),
  inspect(
    'unknown continuous file',
    { mode: 'continuous', relativePath: 'common/continuous_focus/no.txt' },
    'CONTINUOUS_FOCUS_SOURCE_NOT_FOUND',
  ),
  inspect(
    'unknown palette',
    { mode: 'continuous', paletteId: 'no_palette' },
    'CONTINUOUS_FOCUS_PALETTE_NOT_FOUND',
  ),

  render('default', {}),
  render('artifacts only', { png: false, inline: false }),
  render('full view', { view: 'full', relativePath: SMALL }),
  render('game view', { view: 'game', relativePath: SMALL }),
  render('spacing and padding', {
    relativePath: SMALL,
    horizontalSpacing: 200,
    verticalSpacing: 140,
    padding: 10,
    reviewScale: 0.5,
  }),
  render('crops', { relativePath: SMALL, cropFocusIds: ['ps_left'] }),
  render('branch crops', { relativePath: SMALL, cropBranchIds: ['ps_root'] }),
  render('continuous', { mode: 'continuous', relativePath: CONTINUOUS }),
  render('continuous columns', {
    mode: 'continuous',
    relativePath: PALETTES,
    paletteId: 'parity_palette_b',
    columns: 3,
    padding: 24,
  }),
  render('tree id required', { relativePath: MULTI }, 'FOCUS_TREE_ID_REQUIRED'),
  render('unknown tree', { treeId: 'no_tree' }, 'FOCUS_TREE_NOT_FOUND'),
  render(
    'unknown file',
    { relativePath: 'common/national_focus/no.txt' },
    'FOCUS_SOURCE_NOT_FOUND',
  ),
  // The input schema refuses this before FOCUS_CROP_REQUIRES_RASTER can.
  render('crop without png', { png: false, cropFocusIds: ['ps_left'], relativePath: SMALL }),
  render(
    'unknown crop focus',
    { relativePath: SMALL, cropFocusIds: ['nobody'] },
    'FOCUS_CROP_FOCUS_MISSING',
  ),
  render(
    'palette id required',
    { mode: 'continuous', relativePath: PALETTES },
    'CONTINUOUS_FOCUS_PALETTE_ID_REQUIRED',
  ),

  inspect('broken sidecar', { relativePath: SIDECAR }, 'FOCUS_PLANNING_SIDECAR_INVALID'),

  rewrite('authored unchanged', {}, { plan: small() }),
  rewrite('authored moved focus', {}, { plan: small(moveLeft) }),
  rewrite('authored added focus', {}, { plan: small(addFocus) }),
  rewrite('authored removed focus', {}, { plan: small(removeRight) }),
  rewrite(
    'authored new file',
    { relativePath: 'common/national_focus/parity_new.txt', createIfMissing: true },
    { plan: small(rename('parity_new_tree')) },
  ),
  rewrite('compact with plan', { layoutMode: 'compact' }, { plan: small() }),
  rewrite('compact', { layoutMode: 'compact', treeId: 'parity_small_tree' }),
  rewrite('compact selection', {
    layoutMode: 'compact',
    treeId: 'parity_small_tree',
    compactFocusIds: ['ps_left'],
  }),
  rewrite('compact pinned', {
    layoutMode: 'compact',
    treeId: 'parity_small_tree',
    pinnedFocusIds: ['ps_left'],
  }),
  rewrite('compact large tree', { layoutMode: 'compact', relativePath: FILE, treeId: TREE }),
  rewrite('engine', { layoutMode: 'engine', treeId: 'parity_small_tree' }),
  rewrite(
    'authored placement',
    { placement: { focusIds: ['ps_new'], anchorId: 'ps_new', preferSide: 'right' } },
    { plan: small(addFocus) },
  ),
  rewrite('answer before check', { answerBeforeCheck: true }, { plan: small(moveLeft) }),
  rewrite(
    'continuous unchanged',
    { mode: 'continuous', relativePath: PALETTES },
    { plan: palette() },
  ),
  rewrite(
    'continuous changed icon',
    { mode: 'continuous', relativePath: PALETTES },
    {
      plan: palette((plan) => {
        plan.focuses[0]!.icons = [{ ...plan.focuses[0]!.icons[0]!, sprite: 'GFX_other' }];
      }),
    },
  ),
  rewrite(
    'unknown file',
    {
      relativePath: 'common/national_focus/no.txt',
      layoutMode: 'compact',
      treeId: 'parity_small_tree',
    },
    { refusal: 'FOCUS_SOURCE_NOT_FOUND' },
  ),
  rewrite(
    'unknown tree',
    { layoutMode: 'compact', treeId: 'no_tree' },
    { refusal: 'FOCUS_TREE_NOT_FOUND' },
  ),
  rewrite(
    'path outside focus roots',
    { relativePath: 'common/decisions/synthetic_acceptance.txt', createIfMissing: true },
    { plan: small(), refusal: 'FOCUS_SOURCE_PATH_INVALID' },
  ),
  rewrite(
    'create on existing source',
    { createIfMissing: true },
    { plan: small(rename('parity_other')), refusal: 'FOCUS_CREATE_REQUIRES_NEW_SOURCE' },
  ),
  rewrite(
    'source changed since the plan',
    {},
    {
      plan: small((plan) => {
        moveLeft(plan);
        plan.provenance.sourceHash = '0'.repeat(64);
        plan.provenance.importedPlanHash = '1'.repeat(64);
      }),
      refusal: 'FOCUS_SOURCE_CHANGED_SINCE_PLAN',
    },
  ),
  rewrite(
    'raw tree field',
    {},
    {
      plan: small((plan) => plan.rawPassthrough.push(RAW_ENTRY)),
      refusal: 'FOCUS_UNSAFE_RAW_TREE_REWRITE',
    },
  ),
  rewrite(
    'raw focus field',
    {},
    {
      plan: small((plan) => focusOf(plan, 'ps_left').rawPassthrough.push(RAW_ENTRY)),
      refusal: 'FOCUS_UNSAFE_RAW_FIELD_REWRITE',
    },
  ),
  rewrite(
    'commented prerequisite',
    { relativePath: COMMENTED },
    {
      files: {
        [COMMENTED]: smallTree('parity_commented', 'pc').replace(
          'prerequisite = { focus = pc_root }',
          'prerequisite = { focus = pc_root # why\n }',
        ),
      },
      plan: {
        from: COMMENTED,
        id: 'parity_commented',
        edit: (plan) => {
          focusOf(plan, 'pc_left').prerequisites.groups[0]!.focusIds = ['pc_right'];
        },
      },
      refusal: 'FOCUS_UNSAFE_COMMENTED_REWRITE',
    },
  ),
  rewrite(
    'placement of an unknown focus',
    { layoutMode: 'engine', treeId: 'parity_small_tree', placement: { focusIds: ['nobody'] } },
    { refusal: 'FOCUS_PLACEMENT_INVALID' },
  ),
  rewrite(
    'compact unknown selection',
    { layoutMode: 'compact', treeId: 'parity_small_tree', compactFocusIds: ['nobody'] },
    { refusal: 'FOCUS_COMPACT_SELECTION_UNKNOWN' },
  ),
  rewrite(
    'compact unknown symmetry',
    {
      layoutMode: 'compact',
      treeId: 'parity_small_tree',
      symmetryGroups: [
        { centerFocusId: 'ps_root', pairs: [{ leftFocusId: 'no_a', rightFocusId: 'no_b' }] },
      ],
    },
    { refusal: 'FOCUS_COMPACT_SYMMETRY_UNKNOWN' },
  ),
  rewrite(
    'compact symmetry focus twice',
    {
      layoutMode: 'compact',
      treeId: 'parity_small_tree',
      symmetryGroups: [
        { centerFocusId: 'ps_root', pairs: [{ leftFocusId: 'ps_left', rightFocusId: 'ps_left' }] },
      ],
    },
    { refusal: 'FOCUS_COMPACT_SYMMETRY_DUPLICATE' },
  ),
  rewrite(
    'continuous path invalid',
    { mode: 'continuous', createIfMissing: true },
    { plan: palette(), refusal: 'CONTINUOUS_FOCUS_SOURCE_PATH_INVALID' },
  ),
  rewrite(
    'continuous unknown file',
    { mode: 'continuous', relativePath: 'common/continuous_focus/no.txt' },
    { plan: palette(), refusal: 'CONTINUOUS_FOCUS_SOURCE_NOT_FOUND' },
  ),
  rewrite(
    'continuous unknown palette',
    { mode: 'continuous', relativePath: PALETTES },
    { plan: palette(rename('no_palette')), refusal: 'CONTINUOUS_FOCUS_PALETTE_NOT_FOUND' },
  ),
  rewrite(
    'continuous create on existing source',
    { mode: 'continuous', relativePath: PALETTES, createIfMissing: true },
    { plan: palette(rename('no_palette')), refusal: 'CONTINUOUS_FOCUS_CREATE_REQUIRES_NEW_SOURCE' },
  ),
];

const SCHEMAS = {
  focus_inspect: focusInspectRequestSchema,
  focus_render: focusRenderRequestSchema,
  focus_rewrite: focusRewriteRequestSchema,
} as const;

const cleanup: string[] = [];
afterAll(async () => {
  for (const directory of cleanup.splice(0)) await rm(directory, { recursive: true, force: true });
});

/** A fresh copy of the fixture mod with the extra synthetic sources, and a server on it. */
async function side(item: Case) {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-focus-parity-'));
  cleanup.push(temporary);
  const mod = path.join(temporary, 'mod');
  await cp(path.join(repositoryRoot, 'fixtures', 'focus', 'workspace'), mod, { recursive: true });
  const write = async (relativePath: string, text: string) => {
    const target = path.join(mod, ...relativePath.split('/'));
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, text, 'utf8');
  };
  await write(SMALL, smallTree('parity_small_tree', 'ps'));
  await write(MULTI, `${smallTree('parity_multi_a', 'pa')}${smallTree('parity_multi_b', 'pb')}`);
  await write(EMPTY, '# no tree here\n');
  await write(
    PALETTES,
    ['a', 'b']
      .map(
        (letter) =>
          `continuous_focus_palette = {\n\tid = parity_palette_${letter}\n\tposition = { x = 50 y = 1000 }\n\tfocus = { id = parity_continuous_${letter} icon = GFX_synthetic_focus }\n}\n`,
      )
      .join(''),
  );
  // Read by the sidecar case alone: every other inspect of all files would refuse it too.
  if (item.args.relativePath === SIDECAR) {
    await write(SIDECAR, smallTree('parity_sidecar', 'pd'));
    await write(SIDECAR.replace('.txt', '.focus-plan.json'), '{');
  }
  for (const [relativePath, text] of Object.entries(item.files ?? {}))
    await write(relativePath, text);
  const engine = new CoreEngine(
    await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(temporary, 'server-state'),
        workspaces: [{ id: WORKSPACE, name: 'Focus parity fixture', root: mod }],
      }),
    ),
  );
  await engine.initialize();
  return { temporary, mod, engine };
}

type Side = Awaited<ReturnType<typeof side>>;

interface Answer {
  value: unknown;
  milliseconds: number;
  /** The source the call was about, as it is after the call. */
  source?: string;
}

async function sourceAfter(on: Side, item: Case): Promise<string | undefined> {
  if (item.tool !== 'focus_rewrite') return undefined;
  const relativePath = item.args.relativePath as string;
  try {
    return await readFile(path.join(on.mod, ...relativePath.split('/')), 'utf8');
  } catch {
    return '<missing>';
  }
}

/** The arguments of a case on one side, with the plan read from that side's source. */
async function argumentsOf(on: Side, item: Case): Promise<Record<string, unknown>> {
  const args = { workspaceId: WORKSPACE, ...item.args };
  if (item.plan === undefined) return args;
  const { from, id, edit } = item.plan;
  const bytes = await readFile(path.join(on.mod, ...from.split('/')));
  const document = parseClausewitz(bytes, `mod:${from}`);
  const plans: readonly { id: string }[] = from.startsWith('common/continuous_focus/')
    ? importContinuousFocusPalettes(document).continuousFocusPalettes
    : importFocusTrees(document).plans;
  const found = plans.find((plan) => plan.id === id);
  if (found === undefined) throw new Error(`fixture plan ${id} is missing`);
  const plan = structuredClone(found) as unknown as EditablePlan;
  edit?.(plan);
  return { ...args, plan };
}

async function typescriptAnswer(on: Side, item: Case): Promise<Answer> {
  const server = createMcpServer(on.engine);
  const client = new Client({ name: 'focus-parity', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  try {
    const args = await argumentsOf(on, item);
    const started = performance.now();
    const answer = await client.callTool({ name: `hoi4.${item.tool}`, arguments: args });
    const milliseconds = performance.now() - started;
    const source = await sourceAfter(on, item);
    return {
      value: answer.structuredContent,
      milliseconds,
      ...(source === undefined ? {} : { source }),
    };
  } finally {
    await client.close();
    await server.close();
  }
}

/** The engine answer, shaped as the server shapes it, or `undefined` without the operation. */
async function rustAnswer(on: Side, item: Case): Promise<Answer> {
  const workspace = on.engine.resolver.get(WORKSPACE, undefined);
  const checked = SCHEMAS[item.tool].safeParse(await argumentsOf(on, item));
  if (!checked.success)
    return {
      value: { status: 'refused by the input schema', issues: checked.error.issues },
      milliseconds: 0,
    };
  const started = performance.now();
  const outcome = await sharedResidentEngine().request(`tool.${item.tool}`, {
    arguments: checked.data,
    workspace,
    toolVersion: PACKAGE_VERSION,
  });
  const milliseconds = performance.now() - started;
  const source = await sourceAfter(on, item);
  const value = outcome.ok
    ? toolResult(outcome.response.result as unknown as Parameters<typeof toolResult>[0])
        .structuredContent
    : errorResult(
        outcome.kind === 'error'
          ? new ServiceError(outcome.code, outcome.message, outcome.details)
          : new ServiceError('ENGINE_UNAVAILABLE', outcome.message, { reason: outcome.reason }),
        WORKSPACE,
      ).structuredContent;
  return { value, milliseconds, ...(source === undefined ? {} : { source }) };
}

const IGNORED_KEYS = new Set([
  'toolVersion',
  'durationMicros',
  'durationMs',
  'createdAt',
  'updatedAt',
  'jobId',
  'transactionId',
]);

function normalized(value: unknown, temporary: string): unknown {
  if (typeof value === 'string') {
    return value.replaceAll('\\', '/').replaceAll(temporary.replaceAll('\\', '/'), '<temporary>');
  }
  if (Array.isArray(value)) return value.map((entry) => normalized(entry, temporary));
  if (value === null || typeof value !== 'object') return value;
  return Object.fromEntries(
    Object.entries(value)
      .filter(([key]) => !IGNORED_KEYS.has(key))
      .map(([key, entry]) => [key, normalized(entry, temporary)]),
  );
}

function shown(value: unknown): string {
  const text = value === undefined ? '<absent>' : JSON.stringify(value);
  return text.length > 200 ? `${text.slice(0, 200)}...` : text;
}

function differences(left: unknown, right: unknown, at: string, found: string[]): void {
  if (Object.is(left, right)) return;
  if (
    left !== null &&
    right !== null &&
    typeof left === 'object' &&
    typeof right === 'object' &&
    Array.isArray(left) === Array.isArray(right)
  ) {
    const a = left as Record<string, unknown>;
    const b = right as Record<string, unknown>;
    for (const key of [...new Set([...Object.keys(a), ...Object.keys(b)])].sort())
      differences(a[key], b[key], `${at}.${key}`, found);
    return;
  }
  found.push(`${at}: TypeScript ${shown(left)} | Rust ${shown(right)}`);
}

describe('focus tools, TypeScript against Rust', () => {
  it('answers every case equally', async () => {
    const hello = await sharedResidentEngine().request('hello');
    const operations = hello.ok
      ? (hello.response.result as { ops: string[] }).ops
      : ([] as string[]);
    const failed: string[] = [];
    for (const item of CASES) {
      const label = `${item.tool} ${item.name}`;
      if (!operations.includes(`tool.${item.tool}`)) {
        process.stdout.write(`PARITY ${label} not built\n`);
        failed.push(`${label}: not built`);
        continue;
      }
      const typescript = await side(item);
      const rust = await side(item);
      const expected = await typescriptAnswer(typescript, item);
      const actual = await rustAnswer(rust, item);
      const found: string[] = [];
      differences(
        normalized(expected.value, typescript.temporary),
        normalized(actual.value, rust.temporary),
        '$',
        found,
      );
      differences(expected.source, actual.source, 'source', found);
      const code = (expected.value as { code?: string } | undefined)?.code;
      if (item.refusal !== undefined && code !== item.refusal)
        found.push(`refusal: the case expects ${item.refusal}, TypeScript answers ${code ?? '?'}`);
      process.stdout.write(
        found.length === 0
          ? `PARITY ${label} equal\n`
          : `PARITY ${label} ${found.length} differences\n${found
              .slice(0, SHOWN_DIFFERENCES)
              .map((line) => `  ${line}\n`)
              .join('')}`,
      );
      process.stdout.write(
        `TIME ${label} TypeScript ${expected.milliseconds.toFixed(1)} ms, Rust ${actual.milliseconds.toFixed(1)} ms\n`,
      );
      if (found.length > 0) failed.push(`${label}: ${found.length} differences`);
    }
    expect(failed).toEqual([]);
  });
});
