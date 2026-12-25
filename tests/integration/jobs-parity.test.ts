import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import {
  JobControlService,
  type JobControlName,
} from '../../src/hoi4_agent_tools/core/job-controls.js';
import { JobService } from '../../src/hoi4_agent_tools/core/job-service.js';
import { currentJobOwner } from '../../src/hoi4_agent_tools/core/job-store.js';
import type { OperationContext } from '../../src/hoi4_agent_tools/core/operation-context.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { comparable, differences, engineNotBuilt, ParityReport, timed } from '../helpers/parity.js';
import { JobControlService as TypeScriptJobControls } from '../helpers/typescript-job-controls.js';

/**
 * `hoi4.job_inspect` and `hoi4.job_cancel` of the engine against the TypeScript controls they
 * replace, on one job store that the TypeScript side writes. The engine must read those records.
 * A cancel changes its job, so each side of a cancel case gets a job of its own, prepared alike.
 */

const WORKSPACE = 'jobs-parity';
const OTHER = 'jobs-parity-other';

let temporary = '';
let engine: CoreEngine;
let stateless: CoreEngine;
let jobs: JobService;
let serial = 0;

async function configured(withState: boolean): Promise<CoreEngine> {
  const workspaces = [];
  for (const id of [WORKSPACE, OTHER]) {
    const root = path.join(temporary, id);
    await mkdir(root, { recursive: true });
    workspaces.push({ id, name: id, root });
  }
  return new CoreEngine(
    await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        ...(withState ? { serverStateRoot: path.join(temporary, 'state') } : {}),
        workspaces,
        http: {
          principals: [
            { principal: 'alice', workspaceIds: [WORKSPACE] },
            { principal: 'bob', workspaceIds: [WORKSPACE] },
          ],
        },
      }),
    ),
  );
}

beforeAll(async () => {
  temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-jobs-parity-'));
  engine = await configured(true);
  stateless = await configured(false);
  jobs = await JobService.create(engine.resolver);
});

afterAll(async () => {
  await rm(temporary, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 });
});

type State =
  | 'queued'
  | 'running'
  | 'running-without-total'
  | 'completed'
  | 'completed-plain'
  | 'completed-error'
  | 'failed'
  | 'failed-without-details'
  | 'failed-large-details'
  | 'cancelled';

async function job(state: State, mutation = false, principal?: string): Promise<string> {
  serial += 1;
  const { record } = await jobs.submit(
    WORKSPACE,
    {
      toolName: mutation ? 'hoi4.focus_rewrite' : 'hoi4.focus_inspect',
      arguments: { workspaceId: WORKSPACE, serial },
      mutation,
      requestKey: `parity-${serial}`,
    },
    principal,
  );
  if (state === 'queued') return record.id;
  if (state === 'cancelled') {
    await jobs.cancel(WORKSPACE, record.id, principal);
    return record.id;
  }
  const scope = jobs.scope(WORKSPACE, principal);
  const owner = currentJobOwner();
  await jobs.store.claim(scope, record.id, owner);
  const update = (patch: Parameters<typeof jobs.store.updateOwned>[3]) =>
    jobs.store.updateOwned(scope, record.id, owner.token, patch);
  const structuredContent = { status: 'ok', code: 'OK', data: { count: 2.5, name: 'x', list: [] } };
  if (state === 'running')
    await update({ progress: { completed: 1, total: 3, message: 'Working ß 👍' } });
  else if (state === 'running-without-total')
    await update({ progress: { completed: 0.5, message: '' } });
  else if (state === 'completed')
    await update({
      status: 'completed',
      result: {
        content: [{ type: 'text', text: 'done' }],
        structuredContent,
        _meta: { kept: { nested: true } },
      },
    });
  else if (state === 'completed-plain')
    await update({
      status: 'completed',
      result: { content: [], structuredContent },
    });
  else if (state === 'completed-error')
    await update({
      status: 'completed',
      result: { content: [{ type: 'text', text: 'refused' }], isError: true },
    });
  else if (state === 'failed')
    await update({
      status: 'failed',
      failure: {
        code: 'FOCUS_SOURCE_STALE',
        message: 'The source changed',
        details: { path: 'common/national_focus/a.txt', count: 3, list: [1, 'two', null] },
      },
    });
  else if (state === 'failed-without-details')
    await update({ status: 'failed', failure: { code: 'INTERNAL_ERROR', message: 'Failed' } });
  else
    await update({
      status: 'failed',
      failure: {
        code: 'LIMIT',
        message: 'Large',
        details: { truncated: true, originalBytes: 70_000, omittedKeys: ['a'], details: {} },
      },
    });
  return record.id;
}

interface Case {
  name: string;
  tool: JobControlName;
  /** Prepares what one side calls with; runs once per side. */
  input: () => Promise<{ workspaceId: string; jobId: string }>;
  context?: OperationContext;
  withoutState?: boolean;
}

async function cases(): Promise<Case[]> {
  const list: Case[] = [];
  /** A read: both sides see the same job. */
  const inspect = (
    name: string,
    jobId: string,
    extra: Partial<Case> = {},
    workspaceId = WORKSPACE,
  ) => {
    list.push({
      name,
      tool: 'hoi4.job_inspect',
      input: () => Promise.resolve({ workspaceId, jobId }),
      ...extra,
    });
  };
  const cancel = (
    name: string,
    state: State,
    mutation = false,
    context?: OperationContext,
    principal?: string,
  ) => {
    list.push({
      name,
      tool: 'hoi4.job_cancel',
      input: async () => ({ workspaceId: WORKSPACE, jobId: await job(state, mutation, principal) }),
      ...(context === undefined ? {} : { context }),
    });
  };
  const states: State[] = [
    'queued',
    'running',
    'running-without-total',
    'completed',
    'completed-plain',
    'completed-error',
    'failed',
    'failed-without-details',
    'failed-large-details',
    'cancelled',
  ];
  for (const state of states) {
    inspect(`inspect-${state}`, await job(state));
    cancel(`cancel-${state}`, state);
  }
  inspect('inspect-mutation', await job('queued', true));
  cancel('cancel-mutation', 'queued', true);
  cancel('cancel-mutation-with-write', 'running', true, { scopes: ['hoi4:write'] });
  cancel('cancel-read-without-write', 'queued', false, { scopes: ['hoi4:read'] });
  cancel('refused-scope', 'queued', true, { scopes: ['hoi4:read'] });
  const owned = await job('queued', false, 'alice');
  inspect('inspect-own-principal', owned, { context: { principal: 'alice' } });
  cancel('cancel-own-principal', 'queued', false, { principal: 'alice' }, 'alice');
  inspect('refused-other-principal', owned, { context: { principal: 'bob' } });
  inspect('refused-no-principal', owned);
  inspect('refused-unknown-job', `job_${'0'.repeat(64)}`);
  list.push({
    name: 'refused-cancel-unknown-job',
    tool: 'hoi4.job_cancel',
    input: () => Promise.resolve({ workspaceId: WORKSPACE, jobId: `job_${'0'.repeat(64)}` }),
  });
  inspect('refused-other-workspace', await job('queued'), {}, OTHER);
  inspect('refused-unknown-workspace', await job('queued'), {}, 'no-such-workspace');
  inspect(
    'refused-workspace-grant',
    await job('queued'),
    { context: { principal: 'alice' } },
    OTHER,
  );
  const current = await job('queued');
  inspect(
    'inspect-current',
    current,
    { context: { resolveCurrentWorkspaceId: () => Promise.resolve(WORKSPACE) } },
    'current',
  );
  inspect('refused-malformed-id', 'job_nothing');
  inspect('refused-without-state', current, { withoutState: true });

  // A record changed on disk no longer matches its authentication tag.
  const damaged = await job('queued');
  const stateRoot = path.join(temporary, 'state', 'jobs');
  let changed = 0;
  for (const entry of await readdir(stateRoot, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const file = path.join(entry.parentPath, entry.name);
    const text = await readFile(file, 'utf8');
    if (!text.includes(damaged)) continue;
    const altered = text.replace(/"revision":\s*1\b/u, '"revision":7');
    if (altered !== text) {
      await writeFile(file, altered);
      changed += 1;
    }
  }
  expect(changed, 'the record to damage was not found').toBeGreaterThan(0);
  inspect('refused-damaged-record', damaged);
  return list;
}

describe('job controls against the TypeScript controls', () => {
  it('answers every case the same', async () => {
    const notBuilt = await engineNotBuilt(['tool.job_inspect', 'tool.job_cancel']);
    if (notBuilt !== undefined) process.stdout.write(`PARITY jobs ${notBuilt}\n`);
    expect(notBuilt).toBeUndefined();

    const report = new ParityReport();
    for (const item of await cases()) {
      const core = item.withoutState === true ? stateless : engine;
      const times = { typescriptMs: 0, engineMs: 0 };
      const answers: unknown[] = [];
      const ids: string[] = [];
      for (const side of ['typescript', 'engine'] as const) {
        const controls =
          side === 'engine' ? new JobControlService(core) : new TypeScriptJobControls(core);
        const input = await item.input();
        ids.push(input.jobId);
        const { value, ms } = await timed(async () => {
          try {
            return await controls.call(item.tool, input, item.context ?? {});
          } catch (error) {
            return { thrown: error instanceof Error ? error.message : String(error) };
          }
        });
        times[`${side}Ms`] = ms;
        answers.push(value);
      }
      const [typescript, rust] = answers.map((value, index) =>
        comparable(value, [temporary, ids[index]!]),
      );
      report.record(item.tool, item.name, differences(typescript, rust), times);
    }
    expect(report.failed).toEqual([]);
  }, 600_000);
});
