import { spawn } from 'node:child_process';
import { cp, mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { ALL_TOOLS } from '../helpers/smoke-calls.js';

/**
 * The same client sessions against the TypeScript server and against the npm command, which runs
 * the Rust server: a client must see the same lists, answers, errors, tasks and endings. Each
 * session runs in a fresh copy of the same folder, so paths and hashes are equal too. Deleted
 * with the TypeScript part of the server.
 */

const projectRoot = path.resolve(import.meta.dirname, '..', '..');
const tsxCli = path.join(projectRoot, 'node_modules', 'tsx', 'dist', 'cli.mjs');
const SERVERS = { typescript: 'node-part.ts', rust: 'stdio.ts' } as const;

type Json = Record<string, unknown>;
interface Step {
  /** Messages, or raw lines, written at once. */
  send: Array<Json | string>;
  /** Then wait for the answers to these ids. */
  wait?: Array<number | string>;
  /** Then repeat `send` with a new id until the answer satisfies this. */
  until?: (answer: Json) => boolean;
}
interface Transcript {
  answers: Record<string, unknown>;
  progress: Record<string, number[]>;
  exitCode: number | null;
  failures: string[];
}
interface Session {
  steps: (previous: (id: number | string) => Json) => Generator<Step>;
  configuration?: Json | string | null;
  profiles?: string;
  /** Another engine for the npm command. */
  engine?: string;
}

let root = '';

beforeAll(async () => {
  root = await realpath(await mkdtemp(path.join(tmpdir(), 'hoi4-sessions-')));
});
afterAll(async () => {
  await rm(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
});

const request = (id: number | string, method: string, params?: Json): Json => ({
  jsonrpc: '2.0',
  id,
  method,
  ...(params === undefined ? {} : { params }),
});
const call = (id: number | string, name: string, args?: unknown, extra: Json = {}): Json =>
  request(id, 'tools/call', { name, ...(args === undefined ? {} : { arguments: args }), ...extra });
const hello = (id: number, protocolVersion = '2025-11-25'): Step => ({
  send: [
    request(id, 'initialize', {
      protocolVersion,
      capabilities: {},
      clientInfo: { name: 'session', version: '1' },
    }),
    { jsonrpc: '2.0', method: 'notifications/initialized' },
  ],
  wait: [id],
});

/** What differs between two runs of one server: times and random ids. */
function stable(value: unknown): unknown {
  const text = JSON.stringify(value)
    .replaceAll(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z/gu, '<time>')
    .replaceAll(/(?:job|task)_[0-9a-f]{64}/gu, '<job>')
    .replaceAll(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu, '<uuid>')
    .replaceAll(/"(\w*(?:Ms|Milliseconds|Bytes|pid|revision|ttl))":\d+/gu, '"$1":0');
  return JSON.parse(text) as unknown;
}

async function run(server: keyof typeof SERVERS, session: Session): Promise<Transcript> {
  const folder = path.join(root, 'run');
  await rm(folder, { recursive: true, force: true, maxRetries: 20, retryDelay: 200 });
  const mod = path.join(folder, 'mod');
  await cp(path.join(projectRoot, 'fixtures', 'focus', 'workspace'), mod, { recursive: true });
  await mkdir(path.join(folder, 'home'), { recursive: true });
  const config = path.join(folder, 'config.json');
  const configuration =
    session.configuration === undefined
      ? {
          version: 1,
          serverStateRoot: path.join(folder, 'state'),
          workspaces: [{ id: 'fixture', name: 'Fixture', root: mod }],
        }
      : session.configuration;
  if (configuration !== null)
    await writeFile(
      config,
      typeof configuration === 'string' ? configuration : JSON.stringify(configuration),
    );
  const home = path.join(folder, 'home');
  const child = spawn(
    process.execPath,
    [tsxCli, path.join(projectRoot, 'src', 'bin', SERVERS[server])],
    {
      cwd: folder,
      env: {
        ...process.env,
        HOME: home,
        USERPROFILE: home,
        LOCALAPPDATA: home,
        XDG_DATA_HOME: home,
        XDG_STATE_HOME: home,
        HOI4_AGENT_CONFIG: config,
        HOI4_AGENT_TOOLS_PROFILES: session.profiles ?? 'all',
        ...(session.engine === undefined ? {} : { HOI4_ENGINE: session.engine }),
        TSX_TSCONFIG_PATH: path.join(projectRoot, 'tsconfig.json'),
      },
      stdio: ['pipe', 'pipe', 'pipe'],
      windowsHide: true,
    },
  );
  const answers = new Map<number | string, Json>();
  const progress: Record<string, number[]> = {};
  let waiting: (() => void) | undefined;
  let pending = '';
  let stderr = '';
  child.stdin.on('error', () => undefined);
  child.stderr.on('data', (chunk: Buffer) => (stderr += chunk.toString('utf8')));
  child.stdout.setEncoding('utf8').on('data', (chunk: string) => {
    pending += chunk;
    const lines = pending.split('\n');
    pending = lines.pop() ?? '';
    for (const line of lines) {
      const message = JSON.parse(line) as Json;
      if (message.method === 'notifications/progress') {
        const { progressToken, progress: value } = message.params as {
          progressToken: string;
          progress: number;
        };
        (progress[progressToken] ??= []).push(value);
      } else if (typeof message.id === 'number' || typeof message.id === 'string') {
        expect(answers.has(message.id), `two answers to ${message.id}`).toBe(false);
        answers.set(message.id, message);
      }
    }
    waiting?.();
  });
  const exited = new Promise<number | null>((resolve) => {
    child.once('close', (code) => {
      resolve(code);
      waiting?.();
    });
  });
  const answered = async (id: number | string): Promise<void> => {
    const deadline = Date.now() + 120_000;
    while (!answers.has(id)) {
      if (child.exitCode !== null) return;
      if (Date.now() > deadline)
        throw new Error(`${server}: no answer to ${id}\n${stderr.slice(-2_000)}`);
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, 1_000);
        waiting = () => {
          clearTimeout(timer);
          resolve();
        };
      });
    }
  };
  const write = (messages: Step['send']): void => {
    child.stdin.write(
      messages
        .map((message) => `${typeof message === 'string' ? message : JSON.stringify(message)}\n`)
        .join(''),
    );
  };
  try {
    for (const step of session.steps((id) => answers.get(id) ?? {})) {
      write(step.send);
      for (const id of step.wait ?? []) await answered(id);
      if (step.until !== undefined) {
        const [message] = step.send as [Json];
        const id = message.id as number;
        await answered(id);
        for (let round = 1; !step.until(answers.get(id) ?? {}); round += 1) {
          if (round > 400) throw new Error(`${server}: ${id} never finished`);
          await new Promise((resolve) => setTimeout(resolve, 100));
          answers.delete(id);
          write([message]);
          await answered(id);
        }
      }
    }
    child.stdin.end();
    const exitCode = await Promise.race([
      exited,
      new Promise<never>((_, reject) => {
        setTimeout(() => reject(new Error(`${server} stayed after stdin closed`)), 60_000).unref();
      }),
    ]);
    const failures = stderr
      .split('\n')
      .filter((line) => line.startsWith('{') && line.includes('"level":"error"'))
      .map((line) => JSON.stringify(stable(JSON.parse(line))));
    return {
      answers: Object.fromEntries(
        [...answers].map(([id, message]) => [String(id), stable(message)] as const),
      ),
      progress,
      exitCode,
      // Both parts of the Rust server read the configuration, so each reports its error.
      failures: [...new Set(failures)].sort(),
    };
  } finally {
    if (child.exitCode === null) child.kill('SIGKILL');
  }
}

async function compare(session: Session): Promise<Transcript> {
  const typescript = await run('typescript', session);
  const rust = await run('rust', session);
  expect(rust.answers).toEqual(typescript.answers);
  expect(rust.exitCode).toBe(typescript.exitCode);
  expect(rust.failures).toEqual(typescript.failures);
  expect(Object.keys(rust.progress).sort()).toEqual(Object.keys(typescript.progress).sort());
  for (const values of Object.values(rust.progress))
    for (const [index, value] of values.entries())
      if (index > 0) expect(value).toBeGreaterThan(values[index - 1]!);
  return rust;
}

const focus = { workspaceId: 'fixture' };

describe.skipIf(process.env.HOI4_ENGINE === undefined)('a client of the Rust server', () => {
  it.each(['core', 'map', 'advanced', 'core,map', 'all'])(
    'sees the same handshake, tools and other lists with the profiles %s',
    async (profiles) => {
      const { answers } = await compare({
        profiles,
        *steps() {
          yield hello(1);
          yield {
            send: [
              request(2, 'tools/list'),
              request(3, 'prompts/list'),
              request(4, 'resources/list'),
              request(5, 'resources/templates/list'),
              request(6, 'ping'),
              request(7, 'logging/setLevel', { level: 'warning' }),
            ],
            wait: [2, 3, 4, 5, 6, 7],
          };
        },
      });
      expect(Object.keys(answers)).toHaveLength(7);
    },
    300_000,
  );

  it.each(['2025-06-18', '2024-10-07', '2099-01-01'])(
    'negotiates the protocol revision %s the same way',
    async (version) => {
      await compare({
        *steps() {
          yield hello(1, version);
        },
      });
    },
    300_000,
  );

  it('gets the same answer to calls, prompts and resources', async () => {
    const { answers, progress } = await compare({
      *steps(previous) {
        yield hello(1);
        yield {
          send: [call(2, 'hoi4.focus_inspect', focus, { _meta: { progressToken: 'two' } })],
          wait: [2],
        };
        const { artifacts } = (
          previous(2).result as { structuredContent: { artifacts: Array<{ uri: string }> } }
        ).structuredContent;
        const uri = artifacts[0]!.uri;
        yield {
          send: [
            request(20, 'resources/read', { uri }),
            request(21, 'resources/read', { uri: `${uri}?offset=7&length=90` }),
            request(22, 'resources/read', { uri: `${uri}?metadata=manifest` }),
            request(23, 'resources/read', { uri: `${uri}?length=0` }),
            request(24, 'resources/read', { uri: uri.replace('fixture', 'nowhere') }),
            request(25, 'resources/read', { uri: 'hoi4-agent://server/status?x=1' }),
          ],
          wait: [20, 21, 22, 23, 24, 25],
        };
        yield { send: [call(3, 'hoi4.mod_index', { workspaceId: 'fixture' })], wait: [3] };
        yield { send: [call(4, 'hoi4.localisation_inspect', focus)], wait: [4] };
        yield { send: [call(5, 'hoi4.reference_search', { query: 'focus', ...focus })], wait: [5] };
        yield { send: [call(6, 'hoi4.focus_inspect', {})], wait: [6] };
        yield { send: [call(7, 'hoi4.focus_inspect', { workspaceId: 'nowhere' })], wait: [7] };
        yield {
          send: [
            request(8, 'prompts/get', {
              name: 'hoi4.probability_analysis',
              arguments: { objective: 'weights', sourceHint: 'events/a.txt' },
            }),
            request(9, 'prompts/get', { name: 'hoi4.probability_analysis', arguments: {} }),
            request(10, 'prompts/get', { name: 'nothing' }),
            request(11, 'resources/read', { uri: 'hoi4-agent://workspace/x/nothing' }),
            request(12, 'resources/read', { uri: 'nonsense' }),
          ],
          wait: [8, 9, 10, 11, 12],
        };
      },
    });
    expect(answers['2']).toMatchObject({ result: { structuredContent: { status: 'ok' } } });
    expect(progress.two?.length).toBeGreaterThan(0);
  }, 600_000);

  it('gets the same refusal for a wrong field of every tool, unknown names and broken messages', async () => {
    const tools = [...ALL_TOOLS];
    const { answers } = await compare({
      *steps() {
        yield hello(1);
        yield {
          send: tools.map((tool, index) => call(100 + index, tool, { unexpectedField: 1 })),
          wait: tools.map((_, index) => 100 + index),
        };
        yield {
          send: [
            call(2, 'hoi4.nothing', {}),
            call(3, 'acme.nothing'),
            call(4, 'hoi4.focus_inspect', 'text'),
            call(5, 'hoi4.focus_inspect', { workspaceId: 5, treeId: [] }),
            request(6, 'tools/call', { arguments: {} }),
            request(7, 'tools/call'),
            request(8, 'initialize', { protocolVersion: 3 }),
            request(9, 'no/such'),
            request(10, 'completion/complete', {}),
            request(11, 'logging/setLevel', { level: 'loud' }),
            request('text id', 'ping'),
            'not json',
            '[]',
            '{"jsonrpc":"2.0","id":12,"method":"ping","extra":1}',
            request(13, 'ping'),
          ],
          wait: [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 'text id', 13],
        };
      },
    });
    for (const [index] of tools.entries())
      expect(answers[String(100 + index)]).toMatchObject({
        result: { isError: true, structuredContent: { code: 'INVALID_ARGUMENTS' } },
      });
  }, 600_000);

  it('gets no answer to a cancelled call and an answer to the next one', async () => {
    const { answers } = await compare({
      *steps() {
        yield hello(1);
        yield {
          send: [
            call(2, 'hoi4.mod_health', { workspaceId: 'fixture' }),
            {
              jsonrpc: '2.0',
              method: 'notifications/cancelled',
              params: { requestId: 2, reason: 'changed my mind' },
            },
          ],
        };
        yield { send: [call(3, 'hoi4.focus_inspect', focus)], wait: [3] };
        yield { send: [request(4, 'ping')], wait: [4] };
      },
    });
    expect(Object.keys(answers).sort()).toEqual(['1', '3', '4']);
  }, 600_000);

  it('runs a background task, reads its state and result, and cancels another', async () => {
    const taskOf = (answer: Json): string =>
      (answer.result as { task: { taskId: string } }).task.taskId;
    const { answers } = await compare({
      *steps(previous) {
        yield hello(1);
        yield {
          send: [call(2, 'hoi4.focus_inspect', focus, { task: { ttl: 600_000 } })],
          wait: [2],
        };
        const taskId = taskOf(previous(2));
        yield {
          send: [request(3, 'tasks/get', { taskId })],
          until: (answer) => (answer.result as { status?: string }).status !== 'working',
        };
        yield { send: [request(4, 'tasks/result', { taskId })], wait: [4] };
        yield { send: [request(5, 'tasks/list')], wait: [5] };
        yield {
          send: [call(6, 'hoi4.job_inspect', { workspaceId: 'fixture', jobId: taskId })],
          wait: [6],
        };
        yield {
          send: [request(7, 'tasks/get', { taskId: `job_${'0'.repeat(64)}` })],
          wait: [7],
        };
      },
    });
    expect(answers['4']).toMatchObject({ result: { structuredContent: { status: 'ok' } } });
  }, 600_000);

  it('lists one server in the status resource, with both parts of a session', async () => {
    const session: Session = {
      *steps() {
        yield hello(1);
        yield { send: [call(2, 'hoi4.focus_inspect', focus)], wait: [2] };
        yield { send: [request(3, 'resources/read', { uri: 'hoi4-agent://server/status' })] };
        yield { send: [request(4, 'ping')], wait: [3, 4] };
      },
    };
    const members = async (server: keyof typeof SERVERS): Promise<unknown> => {
      const { answers } = await run(server, session);
      const { contents } = (answers['3'] as { result: { contents: [{ uri: string; text: string }] } })
        .result;
      const status = JSON.parse(contents[0].text) as { current: Json; servers: Json[]; limits: Json };
      expect(status.servers).toHaveLength(1);
      expect(status.current.rssBytes).toBeGreaterThan(0);
      return [Object.keys(status.current).sort(), status.servers[0]!.state, status.limits];
    };
    expect(await members('rust')).toEqual(await members('typescript'));
  }, 300_000);

  it('is answered by the TypeScript server alone when no engine runs', async () => {
    const older = path.join(root, 'older-engine');
    await writeFile(older, '#!/bin/sh\necho "hoi4-engine: unknown command $1" >&2\nexit 2\n', {
      mode: 0o755,
    });
    // Windows starts no script as a program, which is one more engine that does not run.
    for (const engine of [path.join(root, 'missing-engine'), older]) {
      const { answers } = await compare({
        engine,
        *steps() {
          yield hello(1);
          yield { send: [request(2, 'tools/list')], wait: [2] };
        },
      });
      expect(Object.keys(answers)).toEqual(['1', '2']);
    }
  }, 300_000);

  it('ends the same way when the client closes early', async () => {
    const { exitCode } = await compare({
      *steps() {
        yield hello(1);
        yield { send: [call(2, 'hoi4.focus_inspect', focus)] };
      },
    });
    expect(exitCode).toBe(0);
    await compare({
      *steps() {
        // A client that connects and leaves without a word.
        yield { send: [] };
      },
    });
  }, 600_000);

  it.each([
    ['is missing', null],
    ['is not JSON', '{'],
    ['has another version', { version: 7 }],
    ['has an unknown setting', { version: 1, nothing: true }],
    ['names a mod folder that does not exist', { version: 1, modRoots: ['/nowhere/at/all'] }],
  ])(
    'gets the same error when the configuration %s',
    async (_, configuration) => {
      await compare({
        configuration,
        *steps() {
          yield hello(1);
          yield {
            send: [
              request(2, 'tools/list'),
              call(3, 'hoi4.focus_inspect', {}),
              call(4, 'hoi4.focus_inspect', { nope: 1 }),
              call(5, 'hoi4.job_inspect', { nope: 1 }),
            ],
            wait: [2, 3, 4, 5],
          };
        },
      });
    },
    300_000,
  );
});
