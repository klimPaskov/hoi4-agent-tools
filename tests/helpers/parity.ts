import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import {
  replaceSharedResidentEngine,
  sharedResidentEngine,
} from '../../src/hoi4_agent_tools/core/resident-engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { buildSyntheticSmokeWorkspace } from './smoke-fixture.js';

/**
 * The comparison of the Rust port: one call on the TypeScript side and the same call on the
 * engine operation. Every case prints `PARITY <tool> <case> equal`, or the number of differences
 * with the first 40, and the time of both sides. A test fails only after all its cases ran.
 */

const SHOWN = 40;

/** Times and the version differ by nature. */
const IGNORED_KEY = /^(?:ms|toolVersion|milliseconds|[a-zA-Z]+Ms)$/u;

export type Files = Readonly<Record<string, string | Buffer>>;

export interface ParityWorkspace {
  id: string;
  /** Files of the mod, by path below its root. */
  files: Files;
}

export interface ParityFixture {
  directory: string;
  engine: CoreEngine;
  serverStateRoot: string;
  /** The mod folder of a workspace. */
  root(id: string): string;
  dispose(): Promise<void>;
}

export async function writeFiles(root: string, files: Files): Promise<void> {
  for (const [relative, content] of Object.entries(files)) {
    const file = path.join(root, ...relative.split('/'));
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, content);
  }
}

/**
 * The synthetic smoke workspace, once per requested workspace with that workspace's own files on
 * top, all beside one stand-in game folder.
 */
export async function parityFixture(
  workspaces: readonly ParityWorkspace[],
  options: { game?: boolean; gameFiles?: Files } = {},
): Promise<ParityFixture> {
  const directory = await realpath(await mkdtemp(path.join(os.tmpdir(), 'hoi4-parity-')));
  const serverStateRoot = path.join(directory, 'state');
  const roots = new Map<string, string>();
  const registrations = [];
  let game = '';
  let userRoot = '';
  for (const workspace of workspaces) {
    const built = await buildSyntheticSmokeWorkspace(path.join(directory, workspace.id));
    await writeFiles(built.mod, {
      'descriptor.mod': 'name="Parity fixture"\n',
      ...workspace.files,
    });
    if (game === '') {
      game = built.game;
      userRoot = built.userRoot;
      await writeFiles(game, options.gameFiles ?? {});
    }
    roots.set(workspace.id, built.mod);
    registrations.push({
      id: workspace.id,
      name: workspace.id,
      root: built.mod,
      includeGameDlc: false,
      ...(options.game === false ? {} : { gameRoot: game }),
    });
  }
  const configuration = serverConfigurationSchema.parse({
    version: 1,
    serverStateRoot,
    gameUserRoot: userRoot,
    ...(options.game === false ? {} : { gameRoot: game }),
    workspaces: registrations,
  });
  const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
  return {
    directory,
    engine,
    serverStateRoot,
    root: (id) => roots.get(id)!,
    dispose: async () => {
      replaceSharedResidentEngine(undefined);
      await rm(directory, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    },
  };
}

/** The operations the engine under test has; none when there is no engine. */
export async function engineOperations(): Promise<ReadonlySet<string>> {
  const hello = await sharedResidentEngine().request('hello', {}, undefined, {});
  const ops = hello.ok ? (hello.response.result as { ops?: unknown }).ops : undefined;
  return new Set(Array.isArray(ops) ? (ops as string[]) : []);
}

export type Outcome =
  { answered: unknown } | { refused: { code: unknown; message: unknown; details?: unknown } };

async function settle(call: () => Promise<unknown>): Promise<Outcome> {
  try {
    return { answered: await call() };
  } catch (error) {
    const known = error as { code?: unknown; message?: unknown; details?: unknown };
    return {
      refused: {
        code: known.code ?? 'Error',
        message: known.message,
        ...(known.details === undefined ? {} : { details: known.details }),
      },
    };
  }
}

interface Difference {
  path: string;
  typescript: unknown;
  engine: unknown;
}

function collect(left: unknown, right: unknown, at: string, found: Difference[]): void {
  if (Object.is(left, right)) return;
  if (Array.isArray(left) && Array.isArray(right)) {
    if (left.length !== right.length)
      found.push({ path: `${at}.length`, typescript: left.length, engine: right.length });
    for (let index = 0; index < Math.max(left.length, right.length); index += 1)
      collect(left[index], right[index], `${at}[${index}]`, found);
    return;
  }
  if (
    left !== null &&
    right !== null &&
    typeof left === 'object' &&
    typeof right === 'object' &&
    !Array.isArray(left) &&
    !Array.isArray(right)
  ) {
    const a = left as Record<string, unknown>;
    const b = right as Record<string, unknown>;
    for (const key of [...new Set([...Object.keys(a), ...Object.keys(b)])].sort())
      collect(a[key], b[key], `${at}.${key}`, found);
    return;
  }
  found.push({ path: at, typescript: left, engine: right });
}

const clip = (value: unknown): string =>
  (value === undefined ? 'absent' : JSON.stringify(value)).slice(0, 200);

export class Parity {
  readonly #failures: string[] = [];
  readonly #roots: string[];

  constructor(
    private readonly operations: ReadonlySet<string>,
    fixture: ParityFixture,
  ) {
    const roots = [fixture.directory, process.cwd()];
    this.#roots = roots.flatMap((root) => [root, root.replaceAll('\\', '/')]);
  }

  #normalize(value: unknown): unknown {
    if (typeof value === 'string')
      return this.#roots.reduce((text, root) => text.replaceAll(root, '<root>'), value);
    if (Array.isArray(value)) return value.map((entry) => this.#normalize(entry));
    if (value === null || typeof value !== 'object') return value;
    const record = value as Record<string, unknown>;
    // An artifact link holds the store path; its report hash in the data binds its bytes.
    if (typeof record.uri === 'string' && typeof record.mimeType === 'string')
      return { name: this.#normalize(record.name), mimeType: record.mimeType };
    return Object.fromEntries(
      Object.entries(record)
        .filter(([key, member]) => !IGNORED_KEY.test(key) && member !== undefined)
        .map(([key, member]) => [key, this.#normalize(member)]),
    );
  }

  #plain(outcome: Outcome): unknown {
    return this.#normalize(JSON.parse(JSON.stringify(outcome)) as unknown);
  }

  /**
   * One case of one tool. `refusal` names the code the fixture has to provoke: a case that does
   * not reach it proves nothing and counts as a failure. Returns the TypeScript answer.
   */
  async compare(
    tool: string,
    name: string,
    typescript: () => Promise<unknown>,
    engine: () => Promise<unknown>,
    refusal?: string,
  ): Promise<unknown> {
    const label = `${tool} ${name}`;
    const started = performance.now();
    const expected = await settle(typescript);
    const between = performance.now();
    if (refusal !== undefined) {
      const code = 'refused' in expected ? expected.refused.code : 'an answer';
      if (code !== refusal) {
        this.#failures.push(`${label}: expected ${refusal}, TypeScript gave ${String(code)}`);
        process.stdout.write(`PARITY ${label} did not provoke ${refusal}\n`);
      }
    }
    if (!this.operations.has(`tool.${tool}`)) {
      this.#failures.push(`${label}: not built`);
      process.stdout.write(`PARITY ${label} not built\n`);
      return 'answered' in expected ? expected.answered : undefined;
    }
    const resumed = performance.now();
    const actual = await settle(engine);
    const ended = performance.now();
    const found: Difference[] = [];
    collect(this.#plain(expected), this.#plain(actual), '$', found);
    const times = `(typescript ${Math.round(between - started)} ms, engine ${Math.round(ended - resumed)} ms)`;
    if (found.length === 0) process.stdout.write(`PARITY ${label} equal ${times}\n`);
    else {
      this.#failures.push(`${label}: ${found.length} differences`);
      const lines = found
        .slice(0, SHOWN)
        .map(
          (difference) =>
            `  ${difference.path}: typescript ${clip(difference.typescript)} engine ${clip(difference.engine)}`,
        );
      process.stdout.write(
        `PARITY ${label} ${found.length} differences ${times}\n${lines.join('\n')}\n`,
      );
    }
    return 'answered' in expected ? expected.answered : undefined;
  }

  /** Everything that was not equal; a test expects it to be empty after its last case. */
  failures(): readonly string[] {
    return this.#failures;
  }
}
