import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { parseArgs } from 'node:util';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

/**
 * Parity check of the tools of `rust/compat-assets` (docs/rust-port.md): the same calls go to the
 * Node server of a reference checkout and to the server of this one, and the answers are compared.
 * Every case prints its two times; the script reports the full number of differences.
 *
 *   git worktree add --detach .tmp/main origin/main   # then npm ci, npm run build and its engine
 *   npm run build                                     # and this branch's engine
 *   npx tsx scripts/compat-assets-parity.ts --reference .tmp/main \
 *     --reference-engine <binary> --candidate-engine <binary> [--only compat|tech]
 *
 * With `--game DIR --pair MOD --pair OTHER` it compares mode mod on those two real mods, read
 * only, instead of the fixtures.
 *
 * Differences that are meant, and are taken out of the candidate answer before comparing: the
 * removed references of compat_check (`missingReferences`, and the errors and warnings they add),
 * its notes and summary, and the verdict and the order that loses less where references were
 * removed. Times, dates and the server version are ignored.
 *
 * Exit status 1 when anything differs.
 */

const { values } = parseArgs({
  options: {
    reference: { type: 'string' },
    'reference-engine': { type: 'string' },
    'candidate-engine': { type: 'string' },
    only: { type: 'string' },
    game: { type: 'string' },
    pair: { type: 'string', multiple: true },
  },
});

interface Case {
  name: string;
  tool: 'hoi4.compat_check' | 'hoi4.tech_inspect';
  arguments: Record<string, unknown>;
}

interface Workspace {
  id: string;
  name: string;
  root: string;
  kind?: 'game';
  gameRoot?: string;
}

const candidateRoot = process.cwd();
const referenceRoot = path.resolve(values.reference ?? path.join('.tmp', 'main'));
const scratch = await realpath(await mkdtemp(path.join(os.tmpdir(), 'hoi4-parity-')));

async function write(relative: string, text: string): Promise<void> {
  const file = path.join(scratch, ...relative.split('/'));
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, text);
}

/** A game and pairs of mods that exercise every list of a load order. */
async function fixtures(): Promise<{ workspaces: Workspace[]; cases: Case[] }> {
  await write('game/common/ideas/g.txt', 'ideas = { country = { game_idea = { } } }\n');
  await write('game/common/scripted_effects/g.txt', 'game_effect = { add_stability = 0.1 }\n');
  await write(
    'alpha/common/ideas/g.txt',
    'ideas = { country = { game_idea = { } alpha_idea = { } } }\n',
  );
  await write(
    'alpha/common/on_actions/a.txt',
    'on_actions = { on_daily = { events = { s.1 } } }\n',
  );
  await write('alpha/common/scripted_effects/a.txt', 'alpha_effect = { add_stability = 0.1 }\n');
  await write('alpha/events/a.txt', 'add_namespace = s\ncountry_event = { id = s.1 }\n');
  await write('beta/common/ideas/g.txt', 'ideas = { country = { beta_idea = { } } }\n');
  await write('beta/common/on_actions/a.txt', 'on_actions = { on_weekly = { } }\n');
  await write('beta/common/scripted_effects/a.txt', 'beta_effect = { add_stability = 0.1 }\n');
  await write(
    'beta/events/b.txt',
    'add_namespace = s\ncountry_event = {\n id = s.1\n immediate = { alpha_effect = yes }\n}\n',
  );
  await write('gamma/descriptor.mod', 'name="Gamma"\nreplace_path="common/ideas"\n');
  await write('gamma/events/c.txt', 'add_namespace = c\ncountry_event = { id = c.1 }\n');
  await write('game/launcher-settings.json', '{"rawVersion":"1.0"}');
  await write('delta/events/d.txt', 'add_namespace = d\ncountry_event = { id = d.1 }\n');
  const game = path.join(scratch, 'game');
  const mods = ['alpha', 'beta', 'gamma', 'delta'];
  for (const id of ['alpha', 'beta', 'delta'])
    await write(`${id}/descriptor.mod`, `name="${id}"\n`);
  const workspaces: Workspace[] = [
    ...mods.map((id) => ({ id, name: id, root: path.join(scratch, id), gameRoot: game })),
    { id: 'vanilla', name: 'Vanilla', root: game, kind: 'game', gameRoot: game },
  ];
  const compat = (name: string, args: Record<string, unknown>): Case => ({
    name: `compat ${name}`,
    tool: 'hoi4.compat_check',
    arguments: { workspaceId: 'alpha', mode: 'mod', ...args },
  });
  const cases: Case[] = [
    ...mods
      .slice(1)
      .flatMap((other) =>
        [1, 10, 50].map((limit) => compat(`alpha ${other} limit ${limit}`, { other, limit })),
      ),
    compat('gamma delta', { workspaceId: 'gamma', other: 'delta' }),
    {
      name: 'compat patch baseline',
      tool: 'hoi4.compat_check',
      arguments: { workspaceId: 'alpha', mode: 'patch' },
    },
    {
      name: 'compat patch missing build',
      tool: 'hoi4.compat_check',
      arguments: { workspaceId: 'alpha', mode: 'patch', from: '0.1', to: '1.0' },
    },
    compat('unknown other', { other: 'no_such_mod' }),
    compat('other is itself', { other: 'alpha' }),
    compat('other is not a mod', { other: 'vanilla' }),
    compat('no other', {}),
    compat('from in mode mod', { other: 'beta', from: '1.0' }),
  ];
  return { workspaces, cases };
}

/** The synthetic technology fixture: every mode, its options and its refusals. */
function technologyCases(): { workspaces: Workspace[]; cases: Case[] } {
  const workspaces = [
    { id: 'tech', name: 'Technology', root: path.resolve('fixtures', 'technology', 'workspace') },
  ];
  const tech = (args: Record<string, unknown>): Case => ({
    name: `tech ${JSON.stringify(args)}`,
    tool: 'hoi4.tech_inspect',
    arguments: { workspaceId: 'tech', ...args },
  });
  const technologyId = 'synthetic_tech_0003';
  return {
    workspaces,
    cases: [
      tech({ mode: 'scan' }),
      tech({ mode: 'folders' }),
      tech({ mode: 'folders', folderId: 'synthetic_folder_01' }),
      tech({ mode: 'trace', technologyId }),
      ...['prerequisites', 'descendants', 'both'].map((direction) =>
        tech({ mode: 'trace', technologyId, direction, maxDepth: 3, maxNodes: 5 }),
      ),
      tech({ mode: 'explain', technologyId }),
      tech({ mode: 'explain', technologyId, includeSubTechnologies: false }),
      tech({ mode: 'unlocks', technologyId }),
      tech({ mode: 'unlocks', targetKind: 'equipment' }),
      tech({ mode: 'bonus_coverage', categoryId: 'synthetic_category_04' }),
      tech({ mode: 'lint' }),
      tech({ mode: 'lint', classifications: ['confirmed_error', 'probable_defect'] }),
      tech({
        mode: 'impact',
        impact: { kind: 'technology', id: technologyId, operation: 'remove' },
      }),
      tech({
        mode: 'impact',
        impact: { kind: 'category', id: 'synthetic_category_04', operation: 'rename' },
      }),
      tech({ mode: 'helper_expansion' }),
      tech({ mode: 'compare' }),
      tech({ mode: 'explain', technologyId: 'synthetic_tech_9999' }),
      tech({ mode: 'explain' }),
      tech({ mode: 'folders', folderId: 'no_such_folder' }),
      tech({ mode: 'impact' }),
    ],
  };
}

function realPair(): { workspaces: Workspace[]; cases: Case[] } {
  const [first, second] = values.pair ?? [];
  const { game } = values;
  if (first === undefined || second === undefined || game === undefined)
    throw new Error('--pair needs two mod folders and --game');
  const workspaces = [first, second].map((root, index) => ({
    id: `mod${index}`,
    name: path.basename(root),
    root: path.resolve(root),
    gameRoot: path.resolve(game),
  }));
  return {
    workspaces,
    cases: [
      {
        name: `compat ${path.basename(first)} against ${path.basename(second)}`,
        tool: 'hoi4.compat_check',
        arguments: { workspaceId: 'mod0', mode: 'mod', other: 'mod1', limit: 50 },
      },
    ],
  };
}

async function connect(
  root: string,
  engine: string | undefined,
  label: string,
  workspaces: Workspace[],
): Promise<Client> {
  const config = path.join(scratch, `${label}.json`);
  await writeFile(
    config,
    JSON.stringify({
      version: 1,
      serverStateRoot: path.join(scratch, `state-${label}`),
      workspaces,
    }),
  );
  const environment: Record<string, string> = {};
  for (const [key, value] of Object.entries(process.env))
    if (value !== undefined) environment[key] = value;
  environment.HOI4_AGENT_CONFIG = config;
  environment.HOI4_AGENT_TOOLS_PROFILES = 'all';
  if (engine !== undefined) environment.HOI4_ENGINE = path.resolve(engine);
  const client = new Client({ name: 'parity', version: '1' });
  await client.connect(
    new StdioClientTransport({
      command: process.execPath,
      args: [path.join(root, 'dist', 'bin', 'stdio.js')],
      cwd: root,
      env: environment,
      stderr: 'inherit',
    }),
  );
  return client;
}

type Json = unknown;

function isRecord(value: Json): value is Record<string, Json> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

const IGNORED = new Set(['durationMs', 'createdAt', 'generatedAt', 'expiresAt', 'serverVersion']);

function normalize(value: Json): Json {
  if (Array.isArray(value)) return value.map(normalize);
  if (!isRecord(value)) return value;
  return Object.fromEntries(
    Object.entries(value)
      .filter(([key]) => !IGNORED.has(key))
      .map(([key, entry]) => [key, normalize(entry)]),
  );
}

/** Takes the meant differences of compat_check out of both answers. */
function withoutRemovedReferences(reference: Json, candidate: Json): void {
  if (!isRecord(reference) || !isRecord(candidate)) return;
  const orders = candidate.loadOrders;
  if (!Array.isArray(orders)) return;
  let removed = 0;
  for (const order of orders) {
    if (!isRecord(order) || !Array.isArray(order.missingReferences)) continue;
    for (const kind of order.missingReferences) {
      if (!isRecord(kind) || typeof kind.count !== 'number') continue;
      const list =
        kind.kind === 'localisation_key' || kind.kind === 'sprite' ? 'warnings' : 'errors';
      if (typeof order[list] === 'number') order[list] -= kind.count;
      removed += kind.count;
    }
    delete order.missingReferences;
  }
  for (const data of [reference, candidate]) {
    delete data.notes;
    delete data.summary;
    if (removed > 0) {
      delete data.verdict;
      delete data.lessLoss;
    }
  }
}

const show = (value: Json): string =>
  value === undefined ? 'absent' : JSON.stringify(value).slice(0, 200);

function differences(left: Json, right: Json, at: string, found: string[]): void {
  if (Array.isArray(left) && Array.isArray(right) && left.length === right.length) {
    left.forEach((entry, index) => differences(entry, right[index], `${at}[${index}]`, found));
    return;
  }
  if (isRecord(left) && isRecord(right)) {
    for (const key of new Set([...Object.keys(left), ...Object.keys(right)]))
      differences(left[key], right[key], `${at}.${key}`, found);
    return;
  }
  if (JSON.stringify(left) !== JSON.stringify(right))
    found.push(`${at}: ${show(left)} != ${show(right)}`);
}

/** The structured answer, or for a refused call that has none, its text. */
async function answer(client: Client, item: Case): Promise<{ value: Json; ms: number }> {
  const started = Date.now();
  const result = await client.callTool({ name: item.tool, arguments: item.arguments }, undefined, {
    timeout: 900_000,
  });
  const value = normalize(result.structuredContent ?? { content: result.content });
  return { value, ms: Date.now() - started };
}

async function run(workspaces: Workspace[], cases: Case[]): Promise<number> {
  const reference = await connect(
    referenceRoot,
    values['reference-engine'],
    'reference',
    workspaces,
  );
  const candidate = await connect(
    candidateRoot,
    values['candidate-engine'],
    'candidate',
    workspaces,
  );
  let differing = 0;
  try {
    for (const item of cases) {
      const before = await answer(reference, item);
      const after = await answer(candidate, item);
      // Two servers that both failed to start would agree on every case.
      if (item === cases[0] && (!isRecord(before.value) || before.value.status !== 'ok'))
        throw new Error(`The first case did not answer ok: ${show(before.value)}`);
      if (item.tool === 'hoi4.compat_check' && isRecord(before.value) && isRecord(after.value)) {
        // The validation message of compat_check is its summary.
        delete before.value.validation;
        delete after.value.validation;
        withoutRemovedReferences(before.value.data, after.value.data);
      }
      const found: string[] = [];
      differences(before.value, after.value, '', found);
      if (found.length > 0) differing += 1;
      process.stdout.write(
        `${found.length === 0 ? 'same  ' : 'DIFFER'} ${before.ms} ms -> ${after.ms} ms  ${item.name}\n`,
      );
      for (const line of found.slice(0, 5)) process.stdout.write(`         ${line}\n`);
      if (found.length > 5) process.stdout.write(`         ${found.length} differences in all\n`);
    }
  } finally {
    await Promise.all([reference.close(), candidate.close()]);
  }
  return differing;
}

let differing = 0;
let total = 0;
try {
  const sets =
    values.pair === undefined
      ? [
          ...(values.only === 'tech' ? [] : [await fixtures()]),
          ...(values.only === 'compat' ? [] : [technologyCases()]),
        ]
      : [realPair()];
  for (const { workspaces, cases } of sets) {
    differing += await run(workspaces, cases);
    total += cases.length;
  }
} finally {
  await rm(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
}
process.stdout.write(`${differing} of ${total} cases differ\n`);
if (differing > 0) process.exitCode = 1;
