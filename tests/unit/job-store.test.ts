import { mkdir, mkdtemp, open, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { canonicalJson, hashCanonical } from '../../src/hoi4_agent_tools/core/canonical.js';
import {
  JOB_FAILURE_DETAILS_MAX_BYTES,
  JobStore,
  boundedJobFailureDetails,
  currentJobOwner,
  jobFailureFromError,
  jobRetentionExpired,
  jobTaskTiming,
  publishJobRecord,
  type JobRecord,
  type JobRequest,
  type JobScope,
  type JobUpdate,
} from '../../src/hoi4_agent_tools/core/job-store.js';
import { ServiceError } from '../../src/hoi4_agent_tools/core/result.js';
import {
  errorResult,
  publicServiceErrorDetails,
} from '../../src/hoi4_agent_tools/core/operation-result.js';
import { ServerState } from '../../src/hoi4_agent_tools/core/server-state.js';
import { PACKAGE_VERSION } from '../../src/hoi4_agent_tools/version.js';

const roots: string[] = [];
afterEach(async () => {
  vi.restoreAllMocks();
  for (const root of roots.splice(0)) await rm(root, { recursive: true, force: true });
});
const scope: JobScope = {
  workspaceId: 'synthetic',
  workspaceIdentity: 'a'.repeat(64),
  rootFingerprint: 'b'.repeat(64),
  principal: 'alice',
};
const request: JobRequest = {
  toolName: 'hoi4.focus_rewrite',
  arguments: { relativePath: 'common/national_focus/tree.txt' },
  mutation: true,
  requestKey: 'clean-layout-1',
};
async function fixture() {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-job-store-'));
  roots.push(root);
  const state = await ServerState.create(path.join(root, 'state'));
  return { root, state, store: await JobStore.create(state) };
}

async function writeAuthenticatedRecord(state: ServerState, record: JobRecord) {
  const directory = path.join(state.root, 'jobs', hashCanonical(record.scope));
  await mkdir(directory, { recursive: true });
  const file = path.join(directory, `${record.id}.json`);
  await writeFile(
    file,
    canonicalJson({
      record,
      authenticationTag: state.authenticateJournal({ kind: 'job-record.v1', record }),
    }),
  );
  return file;
}

/** A committed pre-hardening receipt, without using the current ID derivation. */
async function legacyReceipt(state: ServerState, toolVersion = PACKAGE_VERSION) {
  const now = new Date().toISOString();
  const record: JobRecord = {
    version: 1,
    id: `job_${hashCanonical({ scope, key: request.requestKey })}`,
    revision: 3,
    scope,
    request,
    requestHash: hashCanonical({ scope, request, toolVersion }),
    toolVersion,
    status: 'completed',
    createdAt: now,
    updatedAt: now,
    cancelRequested: false,
    result: { execution: 'applied', receipt: 'retained-original-result' },
  };
  return { record, file: await writeAuthenticatedRecord(state, record) };
}

describe('persistent job records', () => {
  it('retries only finite Windows sharing violations during atomic publication', async () => {
    const waits: number[] = [];
    let attempts = 0;
    await publishJobRecord('temporary', 'target', {
      platform: 'win32',
      publish: async () => {
        attempts += 1;
        if (attempts < 3) throw Object.assign(new Error('sharing violation'), { code: 'EPERM' });
      },
      wait: async (milliseconds) => {
        waits.push(milliseconds);
      },
    });
    expect(attempts).toBe(3);
    expect(waits).toEqual([5, 10]);

    const busy = Object.assign(new Error('still busy'), { code: 'EBUSY' });
    await expect(
      publishJobRecord('temporary', 'target', {
        platform: 'win32',
        maxAttempts: 2,
        publish: async () => {
          throw busy;
        },
        wait: async () => undefined,
      }),
    ).rejects.toBe(busy);

    let nonWindowsAttempts = 0;
    await expect(
      publishJobRecord('temporary', 'target', {
        platform: 'linux',
        publish: async () => {
          nonWindowsAttempts += 1;
          throw Object.assign(new Error('permission denied'), { code: 'EPERM' });
        },
        wait: async () => undefined,
      }),
    ).rejects.toThrow('permission denied');
    expect(nonWindowsAttempts).toBe(1);
  });

  it.runIf(process.platform === 'win32')(
    'publishes an update while another handle holds the record open for three seconds',
    async () => {
      const { state, store } = await fixture();
      const { record } = await store.submit(scope, request);
      const file = path.join(state.root, 'jobs', hashCanonical(scope), `${record.id}.json`);
      const reader = await open(file, 'r');
      const started = performance.now();
      const released = new Promise<void>((resolve) => {
        setTimeout(() => {
          void reader.close().then(resolve);
        }, 3_000);
      });
      try {
        const updated = await store.update(scope, record.id, 1, { status: 'running' });
        expect(updated.revision).toBe(2);
        expect(performance.now() - started).toBeGreaterThan(2_500);
      } finally {
        await released;
      }
      expect((await store.get(scope, record.id)).status).toBe('running');
    },
  );

  it('admits one execution owner and fences other attempts even when they share a PID', async () => {
    const { state, store } = await fixture();
    const { record } = await store.submit(scope, request);
    const owners = Array.from({ length: 16 }, () => currentJobOwner());
    const stores = await Promise.all(owners.map(() => JobStore.create(state)));
    const attempts = await Promise.allSettled(
      stores.map((value, index) => value.claim(scope, record.id, owners[index]!)),
    );
    expect(attempts.filter(({ status }) => status === 'fulfilled')).toHaveLength(1);
    const claimed = await store.get(scope, record.id);
    const other = owners.find(({ token }) => token !== claimed.owner!.token)!;
    await expect(
      store.updateOwned(scope, record.id, other.token, {
        progress: { completed: 1, message: 'stale' },
      }),
    ).rejects.toMatchObject({ code: 'JOB_OWNER_CHANGED' });
    expect(
      await store.updateOwned(scope, record.id, claimed.owner!.token, {
        progress: { completed: 1, message: 'owned' },
      }),
    ).toMatchObject({ progress: { completed: 1 } });
  });

  it('reclaims a stopped child process into reconciliation without replaying its request', async () => {
    const { store } = await fixture();
    const { record } = await store.submit(scope, request);
    const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], {
      stdio: 'ignore',
      windowsHide: true,
    });
    await once(child, 'spawn');
    try {
      const childOwner = { ...currentJobOwner(), pid: child.pid! };
      await store.claim(scope, record.id, childOwner);
      await expect(store.claim(scope, record.id, currentJobOwner())).rejects.toMatchObject({
        code: 'JOB_OWNER_ACTIVE',
      });
      const stopped = once(child, 'close');
      child.kill();
      await stopped;
      const parent = currentJobOwner();
      const recovered = await store.claim(scope, record.id, parent);
      expect(recovered).toMatchObject({
        recovery: true,
        record: { status: 'reconciling', owner: parent },
      });
      expect(recovered.record.request).toEqual(request);
      await expect(
        store.updateOwned(scope, record.id, childOwner.token, {
          status: 'failed',
          failure: { code: 'LATE', message: 'late child reply' },
        }),
      ).rejects.toMatchObject({ code: 'JOB_OWNER_CHANGED' });
    } finally {
      if (child.exitCode === null && child.signalCode === null) {
        const stopped = once(child, 'close');
        child.kill();
        await stopped;
      }
    }
  });

  it('does not take over unverifiable remote ownership or restart terminal records', async () => {
    const { store } = await fixture();
    const { record } = await store.submit(scope, request);
    const remote = { ...currentJobOwner(), host: 'unverifiable-external-host.invalid' };
    await store.claim(scope, record.id, remote);
    await expect(store.claim(scope, record.id, currentJobOwner())).rejects.toMatchObject({
      code: 'JOB_OWNER_UNRESOLVED',
    });
    await store.updateOwned(scope, record.id, remote.token, {
      status: 'completed',
      result: { execution: 'applied' },
    });
    await expect(store.claim(scope, record.id, currentJobOwner())).rejects.toMatchObject({
      code: 'JOB_TERMINAL',
    });
  });
  it('does not create a job when cancellation precedes admission', async () => {
    const { store } = await fixture();
    const controller = new AbortController();
    controller.abort();
    await expect(store.submit(scope, request, controller.signal)).rejects.toMatchObject({
      name: 'AbortError',
    });
    expect((await store.submit(scope, request)).created).toBe(true);
  });

  it('rejects linked job directories without modifying the destination', async (context) => {
    const { state, root } = await fixture();
    await rm(path.join(state.root, 'jobs'), { recursive: true });
    const outside = path.join(root, 'outside');
    await mkdir(outside);
    await writeFile(path.join(outside, 'sentinel.txt'), 'untouched');
    try {
      await symlink(
        outside,
        path.join(state.root, 'jobs'),
        process.platform === 'win32' ? 'junction' : 'dir',
      );
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'EPERM') return context.skip();
      throw error;
    }
    await expect(JobStore.create(state)).rejects.toMatchObject({ code: 'JOB_RECORD_UNSAFE' });
    expect(await readFile(path.join(outside, 'sentinel.txt'), 'utf8')).toBe('untouched');
  });
  it('deduplicates concurrent submissions across independent store instances and reopening', async () => {
    const { state, store } = await fixture();
    const stores = await Promise.all(Array.from({ length: 16 }, () => JobStore.create(state)));
    const results = await Promise.all(stores.map((value) => value.submit(scope, request)));
    expect(results.filter(({ created }) => created)).toHaveLength(1);
    expect(new Set(results.map(({ record }) => record.id)).size).toBe(1);
    const first = results[0]!.record;
    const reopened = await JobStore.create(await ServerState.create(state.root));
    expect(await reopened.get(scope, first.id)).toEqual(first);
    expect(await store.submit(scope, request)).toEqual({ record: first, created: false });
  });

  it('derives keyed IDs from private server state and a separate cryptographic domain', async () => {
    const first = await fixture();
    const second = await fixture();
    const { record } = await first.store.submit(scope, request);
    expect(record.id).toBe(
      `job_${first.state.authenticateJournal({
        kind: 'job-id.v2',
        scope,
        key: request.requestKey,
      })}`,
    );
    expect(record.id).not.toBe(`job_${hashCanonical({ scope, key: request.requestKey })}`);
    expect(record.id).not.toBe(
      `job_${first.state.authenticateJournal({ scope, key: request.requestKey })}`,
    );
    expect((await second.store.submit(scope, request)).record.id).not.toBe(record.id);
    const reopened = await JobStore.create(await ServerState.create(first.state.root));
    expect(await reopened.submit(scope, request)).toEqual({ record, created: false });
  });

  it('retains one pre-hardening committed receipt across concurrent retries and reopening', async () => {
    const { state, store } = await fixture();
    const { record, file } = await legacyReceipt(state);
    const originalBytes = await readFile(file);
    const stores = await Promise.all(
      Array.from({ length: 16 }, async () => JobStore.create(await ServerState.create(state.root))),
    );
    const results = await Promise.all(stores.map((value) => value.submit(scope, request)));
    for (const retry of results) expect(retry).toEqual({ record, created: false });
    expect(
      await store.submit(scope, {
        ...request,
        protocolTask: { ttl: 60_000, pollInterval: 250 },
      }),
    ).toEqual({ record, created: false });
    expect(await readFile(file)).toEqual(originalBytes);
    expect((await store.list(scope)).records).toEqual([record]);
  });

  it.each(['inputs', 'tool', 'version'] as const)(
    'rejects conflicting %s when retrying a pre-hardening receipt',
    async (changed) => {
      const { state, store } = await fixture();
      const { record, file } = await legacyReceipt(
        state,
        changed === 'version' ? '0.0.0-previous' : PACKAGE_VERSION,
      );
      const originalBytes = await readFile(file);
      const conflicting = {
        ...request,
        ...(changed === 'inputs' ? { arguments: { relativePath: 'other.txt' } } : {}),
        ...(changed === 'tool' ? { toolName: 'hoi4.gui_rewrite' } : {}),
      };
      await expect(store.submit(scope, conflicting)).rejects.toMatchObject({
        code: 'JOB_REQUEST_KEY_CONFLICT',
      });
      expect(await readFile(file)).toEqual(originalBytes);
      expect((await store.list(scope)).records).toEqual([record]);
    },
  );

  it.each(['authentication', 'json', 'request-hash'] as const)(
    'does not create a new execution when a legacy receipt has invalid %s',
    async (damage) => {
      const { state, store } = await fixture();
      const { record, file } = await legacyReceipt(state);
      if (damage === 'json') await writeFile(file, '{broken');
      else if (damage === 'authentication')
        await writeFile(file, canonicalJson({ record, authenticationTag: '0'.repeat(64) }));
      else await writeAuthenticatedRecord(state, { ...record, requestHash: '0'.repeat(64) });
      const damagedBytes = await readFile(file);
      await expect(store.submit(scope, request)).rejects.toMatchObject({
        code: 'JOB_RECORD_INVALID',
      });
      expect(await readFile(file)).toEqual(damagedBytes);
      const newId = `job_${state.authenticateJournal({
        kind: 'job-id.v2',
        scope,
        key: request.requestKey,
      })}`;
      await expect(store.get(scope, newId)).rejects.toMatchObject({ code: 'JOB_NOT_FOUND' });
    },
  );

  it('refuses to select or merge two retained records for the same retry key', async () => {
    const { state, store } = await fixture();
    const { record: current } = await store.submit(scope, request);
    const { record: legacy, file } = await legacyReceipt(state);
    const originalBytes = await readFile(file);
    await expect(store.submit(scope, request)).rejects.toMatchObject({
      code: 'JOB_REQUEST_KEY_AMBIGUOUS',
    });
    expect(await store.get(scope, current.id)).toEqual(current);
    expect(await store.get(scope, legacy.id)).toEqual(legacy);
    expect(await readFile(file)).toEqual(originalBytes);
  });

  it.each(['current', 'legacy'] as const)(
    'does not bypass a damaged %s record by selecting another generation',
    async (generation) => {
      const { state, store } = await fixture();
      const { record: current } = await store.submit(scope, request);
      const { record: legacy } = await legacyReceipt(state);
      const damaged = generation === 'current' ? current : legacy;
      const retained = generation === 'current' ? legacy : current;
      const file = path.join(state.root, 'jobs', hashCanonical(scope), `${damaged.id}.json`);
      await writeFile(file, canonicalJson({ record: damaged, authenticationTag: '0'.repeat(64) }));
      const damagedBytes = await readFile(file);
      await expect(store.submit(scope, request)).rejects.toMatchObject({
        code: 'JOB_RECORD_INVALID',
      });
      expect(await store.get(scope, retained.id)).toEqual(retained);
      expect(await readFile(file)).toEqual(damagedBytes);
    },
  );

  it('deduplicates a rewrite independently of protocol polling and retention hints', async () => {
    const { store } = await fixture();
    const keyed = { ...request, requestKey: 'transport-independent-rewrite' };
    const first = await store.submit(scope, {
      ...keyed,
      protocolTask: { ttl: 60_000, pollInterval: 250 },
    });
    const second = await store.submit(scope, {
      ...keyed,
      protocolTask: { ttl: 120_000, pollInterval: 1_000 },
    });
    expect(second).toEqual({ record: first.record, created: false });
  });

  it.each(['completed', 'failed', 'cancelled'] as const)(
    'renews only visibility for an expired %s rewrite on an exact concurrent retry',
    async (status) => {
      const { state, store } = await fixture();
      const keyed = { ...request, protocolTask: { ttl: 1_000, pollInterval: 250 } };
      const { record } = await store.submit(scope, keyed);
      const running = await store.update(scope, record.id, record.revision, { status: 'running' });
      const original = await store.update(scope, record.id, running.revision, {
        status,
        ...(status === 'completed' ? { result: { execution: 'applied' } } : {}),
        ...(status === 'failed'
          ? { failure: { code: 'TEST_FAILURE', message: 'Retained failure' } }
          : {}),
      });
      const now = Date.parse(original.updatedAt) + 1_001;
      expect(Date.parse(original.createdAt) + jobTaskTiming(original).ttl!).toBe(
        Date.parse(original.updatedAt) + keyed.protocolTask.ttl,
      );
      vi.spyOn(Date, 'now').mockReturnValue(now);
      expect(jobRetentionExpired(original)).toBe(true);
      expect(await store.get(scope, original.id)).toEqual(original);
      await expect(
        store.submit(scope, { ...keyed, arguments: { changed: true } }),
      ).rejects.toMatchObject({ code: 'JOB_REQUEST_KEY_CONFLICT' });
      expect(await store.get(scope, original.id)).toEqual(original);
      const stores = await Promise.all(Array.from({ length: 8 }, () => JobStore.create(state)));
      const retried = await Promise.all(
        stores.map((value) =>
          value.submit(scope, {
            ...keyed,
            protocolTask: { ttl: 60_000, pollInterval: 500 },
          }),
        ),
      );
      const renewed = retried[0]!.record;
      for (const retry of retried) expect(retry).toEqual({ record: renewed, created: false });
      const { taskVisibility, revision, ...preserved } = renewed;
      expect({ ...preserved, revision: original.revision }).toEqual(original);
      expect(revision).toBe(original.revision + 1);
      expect(taskVisibility).toEqual({
        renewedAt: new Date(now).toISOString(),
        expiresAt: new Date(now + 60_000).toISOString(),
      });
      expect(jobTaskTiming(renewed)).toEqual({
        lastUpdatedAt: new Date(now).toISOString(),
        ttl: now + 60_000 - Date.parse(original.createdAt),
      });
      expect(jobRetentionExpired(renewed, now + 59_999)).toBe(false);
      expect(jobRetentionExpired(renewed, now + 60_000)).toBe(true);
      const reopened = await JobStore.create(await ServerState.create(state.root));
      expect(await reopened.get(scope, original.id)).toEqual(renewed);
      // Metadata reads and non-task receipts do not silently renew a task's visibility.
      vi.mocked(Date.now).mockReturnValue(now + 60_001);
      expect(await reopened.submit(scope, request)).toEqual({ record: renewed, created: false });
      await expect(reopened.claim(scope, original.id, currentJobOwner())).rejects.toMatchObject({
        code: 'JOB_TERMINAL',
      });
    },
  );

  it('does not renew expired read-only records or allow generic visibility updates', async () => {
    const { store } = await fixture();
    const keyed = {
      toolName: 'hoi4.event_inspect',
      arguments: {},
      mutation: false,
      requestKey: 'retained-read',
      protocolTask: { ttl: 1_000, pollInterval: 250 },
    };
    const { record } = await store.submit(scope, keyed);
    const running = await store.update(scope, record.id, record.revision, { status: 'running' });
    const original = await store.update(scope, record.id, running.revision, {
      status: 'completed',
      result: { read: true },
    });
    vi.spyOn(Date, 'now').mockReturnValue(Date.parse(original.updatedAt) + 1_001);
    expect(await store.submit(scope, keyed)).toEqual({ record: original, created: false });
    expect(jobRetentionExpired(original)).toBe(true);
    await expect(
      store.update(scope, original.id, original.revision, {
        taskVisibility: { renewedAt: new Date().toISOString(), expiresAt: null },
      } as unknown as JobUpdate),
    ).rejects.toThrow();
    expect(await store.get(scope, original.id)).toEqual(original);
  });

  it.each(['read-only', 'non-terminal', 'reversed-range', 'pre-execution'] as const)(
    'rejects authenticated but structurally invalid %s task-visibility metadata',
    async (invalid) => {
      const { state, store } = await fixture();
      const { record } = await store.submit(scope, {
        ...request,
        mutation: invalid !== 'read-only',
        protocolTask: { ttl: 1_000, pollInterval: 250 },
      });
      const running = await store.update(scope, record.id, record.revision, { status: 'running' });
      const original =
        invalid === 'non-terminal'
          ? running
          : await store.update(scope, record.id, running.revision, {
              status: 'completed',
              result: { retained: true },
            });
      const now = Date.parse(original.updatedAt);
      await writeAuthenticatedRecord(state, {
        ...original,
        taskVisibility: {
          renewedAt: new Date(now + (invalid === 'pre-execution' ? -1 : 1)).toISOString(),
          expiresAt: new Date(now + (invalid === 'reversed-range' ? 0 : 60_000)).toISOString(),
        },
      });
      await expect(store.get(scope, record.id)).rejects.toMatchObject({
        code: 'JOB_RECORD_INVALID',
      });
    },
  );

  it('rejects changed inputs under the same request key and requires keys for writes', async () => {
    const { store } = await fixture();
    await store.submit(scope, request);
    await expect(
      store.submit(scope, { ...request, arguments: { relativePath: 'other.txt' } }),
    ).rejects.toMatchObject({ code: 'JOB_REQUEST_KEY_CONFLICT' });
    const { requestKey: _key, ...withoutKey } = request;
    await expect(store.submit(scope, withoutKey)).rejects.toThrow();
    const first = await store.submit(scope, { ...withoutKey, mutation: false });
    const second = await store.submit(scope, { ...withoutKey, mutation: false });
    expect(first.record.id).not.toBe(second.record.id);
  });

  it('isolates principals, workspaces, and changed root bindings', async () => {
    const { store } = await fixture();
    const { record } = await store.submit(scope, request);
    for (const changed of [
      { ...scope, principal: 'bob' },
      { ...scope, workspaceIdentity: 'c'.repeat(64) },
      { ...scope, rootFingerprint: 'd'.repeat(64) },
    ]) {
      await expect(store.get(changed, record.id)).rejects.toMatchObject({ code: 'JOB_NOT_FOUND' });
      const other = await store.submit(changed, request);
      expect(other.record.id).not.toBe(record.id);
    }
    await expect(store.get(scope, '../outside')).rejects.toThrow();
  });

  it('serializes updates and persists immutable transaction and result-recipe bindings', async () => {
    const { state, store } = await fixture();
    const { record } = await store.submit(scope, request);
    const second = await JobStore.create(state);
    const raced = await Promise.allSettled([
      store.update(scope, record.id, 1, { status: 'running' }),
      second.update(scope, record.id, 1, { status: 'running' }),
    ]);
    expect(raced.filter(({ status }) => status === 'fulfilled')).toHaveLength(1);
    expect(raced.find(({ status }) => status === 'rejected')).toMatchObject({
      reason: { code: 'JOB_REVISION_CONFLICT' },
    });
    const binding = {
      transactionId: 'txn_00000000-0000-0000-0000-000000000001',
      planHash: 'e'.repeat(64),
    };
    await expect(
      store.update(scope, record.id, 2, { writeRecipe: { mode: 'apply' } }),
    ).rejects.toThrow('A write result recipe requires a bound mutation transaction');
    const recipe = { mode: 'apply', filesScanned: 7 };
    const bound = await store.update(scope, record.id, 2, {
      transaction: binding,
      writeRecipe: recipe,
    });
    expect((await second.get(scope, record.id)).transaction).toEqual(binding);
    expect((await second.get(scope, record.id)).writeRecipe).toEqual(recipe);
    await expect(
      store.update(scope, record.id, bound.revision, {
        transaction: { ...binding, planHash: 'f'.repeat(64) },
      }),
    ).rejects.toMatchObject({ code: 'JOB_TRANSACTION_CONFLICT' });
    await expect(
      store.update(scope, record.id, bound.revision, {
        transaction: undefined,
      } as unknown as JobUpdate),
    ).rejects.toMatchObject({ code: 'JOB_TRANSACTION_CONFLICT' });
    await expect(
      store.update(scope, record.id, bound.revision, {
        writeRecipe: { ...recipe, filesScanned: 8 },
      }),
    ).rejects.toMatchObject({ code: 'JOB_WRITE_RECIPE_CONFLICT' });
  });

  it('preserves cancellation requests and cannot restart terminal jobs', async () => {
    const { store } = await fixture();
    let { record } = await store.submit(scope, request);
    record = await store.update(scope, record.id, record.revision, {
      status: 'running',
      cancelRequested: true,
    });
    await expect(
      store.update(scope, record.id, record.revision, { cancelRequested: false }),
    ).rejects.toMatchObject({ code: 'JOB_STATE_CONFLICT' });
    // A cancellation may arrive after a write committed: its actual result wins.
    record = await store.update(scope, record.id, record.revision, {
      status: 'completed',
      result: { execution: 'applied' },
    });
    await expect(
      store.update(scope, record.id, record.revision, { status: 'running' }),
    ).rejects.toMatchObject({ code: 'JOB_STATE_CONFLICT' });
    expect((await store.submit(scope, request)).record).toEqual(record);
  });

  it('rejects invalid outcomes, identity patches, read-only bindings, and progress', async () => {
    const { store } = await fixture();
    let { record } = await store.submit(scope, {
      toolName: 'hoi4.focus_inspect',
      arguments: {},
      mutation: false,
    });
    record = await store.update(scope, record.id, 1, { status: 'running' });
    for (const patch of [
      { status: 'completed' },
      { status: 'failed' },
      { progress: { completed: 2, total: 1, message: 'invalid' } },
      {
        transaction: {
          transactionId: 'txn_00000000-0000-0000-0000-000000000001',
          planHash: 'e'.repeat(64),
        },
      },
      { scope: { ...scope, principal: 'bob' } },
    ]) {
      await expect(
        store.update(scope, record.id, record.revision, patch as JobUpdate),
      ).rejects.toThrow();
      expect(await store.get(scope, record.id)).toEqual(record);
    }
  });

  it('rejects tampered records and keeps the last record when an update exceeds its byte budget', async () => {
    const { state, store } = await fixture();
    const { record } = await store.submit(scope, request);
    const bounded = await JobStore.create(state, 2048);
    await expect(
      bounded.update(scope, record.id, 1, {
        progress: { completed: 0, message: 'x'.repeat(3000) },
      }),
    ).rejects.toMatchObject({ code: 'JOB_RECORD_LIMIT' });
    expect(await store.get(scope, record.id)).toEqual(record);
    const file = path.join(state.root, 'jobs', hashCanonical(scope), `${record.id}.json`);
    const bytes = JSON.parse(await readFile(file, 'utf8')) as { record: { status: string } };
    bytes.record.status = 'running';
    await writeFile(file, JSON.stringify(bytes));
    await expect(store.get(scope, record.id)).rejects.toMatchObject({ code: 'JOB_RECORD_INVALID' });
  });
});

describe('job record sweep', () => {
  it('removes only expired finished read-only records', async () => {
    const { store } = await fixture();
    const readRequest: JobRequest = {
      toolName: 'hoi4.focus_inspect',
      arguments: {},
      mutation: false,
      requestKey: 'sweep-read',
      protocolTask: { ttl: 60_000, pollInterval: 500 },
    };
    const finish = async (requestKey: string) => {
      const { record } = await store.submit(scope, { ...readRequest, requestKey });
      const claimed = await store.claim(scope, record.id, currentJobOwner());
      return store.updateOwned(scope, record.id, claimed.record.owner!.token, {
        status: 'completed',
        result: {},
      });
    };
    const done = await finish('sweep-done');
    const { record: queued } = await store.submit(scope, { ...readRequest, requestKey: 'queued' });
    expect(await store.sweepExpired()).toBe(0);
    const later = Date.now() + 2 * 24 * 60 * 60 * 1000;
    vi.spyOn(Date, 'now').mockReturnValue(later);
    expect(jobRetentionExpired(done)).toBe(true);
    expect(await store.sweepExpired()).toBe(1);
    await expect(store.get(scope, done.id)).rejects.toBeDefined();
    await expect(store.get(scope, queued.id)).resolves.toMatchObject({ status: 'queued' });
  });
});

describe('job failure details (#327)', () => {
  it('keeps details within the limit unchanged and drops empty or unserializable ones', () => {
    const details = { files: ['common/a.txt', 'common/b.txt'], count: 2, nested: { ok: true } };
    expect(boundedJobFailureDetails(details)).toEqual(details);
    expect(boundedJobFailureDetails({})).toBeUndefined();
    expect(boundedJobFailureDetails({ value: 1n })).toBeUndefined();
    // Only the public details are stored: paths, stacks and causes never reach the record.
    expect(
      jobFailureFromError(
        new ServiceError('SYNTHETIC_REFUSAL', 'Refused', {
          files: ['x.txt'],
          absolutePath: '/private/x.txt',
          stack: 'trace',
        }),
      ),
    ).toEqual({ code: 'SYNTHETIC_REFUSAL', message: 'Refused', details: { files: ['x.txt'] } });
    expect(jobFailureFromError(new ServiceError('SYNTHETIC_REFUSAL', 'Refused'))).toEqual({
      code: 'SYNTHETIC_REFUSAL',
      message: 'Refused',
    });
  });

  it('filters nested denied keys and absolute paths from the stored record and the inline answer (#332)', () => {
    const hostPath =
      process.platform === 'win32'
        ? 'C:\\Users\\me\\mod\\events\\a.txt'
        : '/home/me/mod/events/a.txt';
    const details = {
      files: ['events/a.txt', hostPath],
      relative: 'common/national_focus/x.txt',
      nested: {
        absolutePath: hostPath,
        cause: 'secret',
        snippet: 'source text',
        keep: { stack: 'trace', where: `failed at ${hostPath}: bad`, count: 2 },
      },
      list: [{ cause: 'x', name: 'n' }, [{ transactionId: 't', ok: true }]],
    };
    const failure = jobFailureFromError(new ServiceError('SYNTHETIC_REFUSAL', 'Refused', details));
    expect(failure.details).toEqual({
      files: ['events/a.txt', 'a.txt'],
      relative: 'common/national_focus/x.txt',
      nested: { keep: { where: 'failed at a.txt: bad', count: 2 } },
      list: [{ name: 'n' }, [{ ok: true }]],
    });
    const stored = JSON.stringify(failure);
    for (const leaked of ['secret', 'source text', 'trace', 'Users', '/home/me', 'transactionId'])
      expect(stored).not.toContain(leaked);
    const inline = JSON.stringify(
      errorResult(new ServiceError('SYNTHETIC_REFUSAL', 'Refused', details)),
    );
    for (const leaked of ['secret', 'source text', 'trace', 'Users', '/home/me', 'transactionId'])
      expect(inline).not.toContain(leaked);
    // Filtering twice gives the same details, so a stored job rebuilds the same envelope.
    expect(
      jobFailureFromError(new ServiceError('SYNTHETIC_REFUSAL', 'Refused', failure.details!))
        .details,
    ).toEqual(failure.details);
  });

  it.each([
    ['a drive path', 'failed C:\\Users\\me\\mod\\a.txt now', 'failed a.txt now'],
    ['a drive path with spaces', 'C:\\Users\\John Smith\\mod\\a.txt', 'a.txt'],
    ['a UNC path', '\\\\server\\share\\mods\\a.txt', 'a.txt'],
    ['a long path prefix', '\\\\?\\C:\\Users\\me\\a.txt', 'a.txt'],
    ['a file URL', 'file:///home/me/mods/x.txt', 'x.txt'],
    ['a file URL with a drive', 'file:///C:/Users/me/a.txt', 'a.txt'],
    ['a home path', 'read ~/mods/x.txt', 'read x.txt'],
    ['a rooted path', 'open /home/me/mod/events/a.txt: bad', 'open a.txt: bad'],
  ])('reduces %s to its last name (#332)', (_name, text, expected) => {
    const details = publicServiceErrorDetails(
      new ServiceError('SYNTHETIC_REFUSAL', 'Refused', { text, list: [text] }),
    );
    expect(details).toEqual({ text: expected, list: [expected] });
    for (const leaked of ['Users', 'John', 'server', 'home', 'mods/', 'share'])
      expect(JSON.stringify(details)).not.toContain(leaked);
  });

  it.each([
    ['see /home/me/a.txt and events/b.txt for details', 'see a.txt and events/b.txt for details'],
    ['failed at /home/me/mod, retry common/x.txt', 'failed at mod, retry common/x.txt'],
    ['path=/home/me/a.txt;next=/home/me/b.txt', 'path=a.txt;next=b.txt'],
    ['in (/home/me/a.txt) or C:\\Users\\me\\b.txt.', 'in (a.txt) or b.txt.'],
  ])('ends a path at punctuation and prose, not at the next path (#332): %s', (text, expected) => {
    expect(
      publicServiceErrorDetails(new ServiceError('SYNTHETIC_REFUSAL', 'Refused', { text })),
    ).toEqual({ text: expected });
  });

  it('keeps a __proto__ key as data and does not change the prototype (#332)', () => {
    const details = publicServiceErrorDetails(
      new ServiceError(
        'SYNTHETIC_REFUSAL',
        'Refused',
        JSON.parse('{"__proto__":{"polluted":1},"nested":{"__proto__":2}}') as Record<
          string,
          unknown
        >,
      ),
    );
    expect(Object.keys(details)).toEqual(['__proto__', 'nested']);
    expect(Object.getPrototypeOf(details)).toBe(Object.prototype);
    expect(({} as Record<string, unknown>).polluted).toBeUndefined();
    expect(JSON.stringify(details)).toBe('{"__proto__":{"polluted":1},"nested":{"__proto__":2}}');
  });

  it('keeps relative paths and ordinary slashes in text (#332)', () => {
    const details = { path: 'common/national_focus/x.txt', note: 'on/off and a / b and c/d' };
    expect(
      publicServiceErrorDetails(new ServiceError('SYNTHETIC_REFUSAL', 'Refused', details)),
    ).toEqual(details);
  });

  it('removes denied keys in any case or spelling, and reduces paths used as keys (#332)', () => {
    const hostPath = process.platform === 'win32' ? 'C:\\Users\\me\\a.txt' : '/home/me/a.txt';
    const details = publicServiceErrorDetails(
      new ServiceError('SYNTHETIC_REFUSAL', 'Refused', {
        Cause: 'x',
        STACK: 'x',
        AbsolutePath: 'x',
        absolute_path: 'x',
        'plan-hash': 'x',
        plan_hash: 'x',
        nested: { Transaction_Id: 'x', keep: 1 },
        byPath: { [hostPath]: 1, ['/other/a.txt']: 2 },
      }),
    );
    expect(details).toEqual({ nested: { keep: 1 }, byPath: { 'a.txt': 1, 'a.txt_2': 2 } });
  });

  it('keeps dates, maps, sets and errors readable and path-free (#332)', () => {
    const details = publicServiceErrorDetails(
      new ServiceError('SYNTHETIC_REFUSAL', 'Refused', {
        when: new Date(0),
        map: new Map([['k', 1]]),
        set: new Set(['a']),
        error: new Error('bad /home/me/x.txt'),
      }),
    );
    expect(details).toEqual({
      when: '1970-01-01T00:00:00.000Z',
      map: { k: 1 },
      set: ['a'],
      error: 'Error: bad x.txt',
    });
  });

  it('removes absolute paths from the stored and inline message (#332)', () => {
    const error = new ServiceError('SYNTHETIC_REFUSAL', 'Cannot read C:\\Users\\me\\mod\\a.txt');
    expect(jobFailureFromError(error).message).toBe('Cannot read a.txt');
    expect(JSON.stringify(errorResult(error))).not.toContain('Users');
  });

  it('replaces cyclic and too deep details with a marker instead of dropping them (#332)', () => {
    const cyclic: Record<string, unknown> = { name: 'loop' };
    cyclic.self = cyclic;
    let deep: Record<string, unknown> = { leaf: true };
    for (let level = 0; level < 20; level += 1) deep = { inner: deep };
    const shared = { ok: 1 };
    const details = publicServiceErrorDetails(
      new ServiceError('SYNTHETIC_REFUSAL', 'Refused', { cyclic, deep, a: shared, b: shared }),
    );
    expect((details.cyclic as Record<string, unknown>).self).toBe('[details omitted: cyclic]');
    expect(JSON.stringify(details.deep)).toContain('[details omitted: nested too deeply]');
    expect(details).toMatchObject({ a: { ok: 1 }, b: { ok: 1 } });
    expect(
      jobFailureFromError(new ServiceError('SYNTHETIC_REFUSAL', 'Refused', { cyclic })),
    ).toMatchObject({ details: { cyclic: { name: 'loop', self: '[details omitted: cyclic]' } } });
  });

  it('cuts oversized details to a deterministic marked shape within the limit', () => {
    const big = 'x'.repeat(40 * 1024);
    const details = { a_small: 1, b_large: big, c_large: big, d_small: ['kept'] };
    const bounded = boundedJobFailureDetails(details)!;
    const originalBytes = Buffer.byteLength(canonicalJson(details));
    expect(bounded).toEqual({
      truncated: true,
      originalBytes,
      maximumBytes: JOB_FAILURE_DETAILS_MAX_BYTES,
      omittedKeyCount: 1,
      omittedKeys: ['c_large'],
      details: { a_small: 1, b_large: big, d_small: ['kept'] },
    });
    expect(Buffer.byteLength(canonicalJson(bounded))).toBeLessThanOrEqual(
      JOB_FAILURE_DETAILS_MAX_BYTES,
    );
    expect(
      boundedJobFailureDetails({ d_small: ['kept'], c_large: big, b_large: big, a_small: 1 }),
    ).toEqual(bounded);
    // A single member larger than the limit is omitted whole, and many names are listed capped.
    const many = Object.fromEntries(
      Array.from({ length: 200 }, (_, index) => [`k${String(index).padStart(3, '0')}`, big]),
    );
    const capped = boundedJobFailureDetails({ huge: 'y'.repeat(100 * 1024), ...many })!;
    expect(capped).toMatchObject({ truncated: true, omittedKeyCount: 200 });
    expect(capped.omittedKeys).toHaveLength(64);
    expect(Buffer.byteLength(canonicalJson(capped))).toBeLessThanOrEqual(
      JOB_FAILURE_DETAILS_MAX_BYTES,
    );
  });

  it('stores and reloads failure details, and refuses details over the limit', async () => {
    const { store } = await fixture();
    const { record } = await store.submit(scope, request);
    const running = await store.update(scope, record.id, record.revision, { status: 'running' });
    await expect(
      store.update(scope, record.id, running.revision, {
        status: 'failed',
        failure: { code: 'TOO_BIG', message: 'x', details: { blob: 'x'.repeat(70 * 1024) } },
      }),
    ).rejects.toThrow();
    const failed = await store.update(scope, record.id, running.revision, {
      status: 'failed',
      failure: { code: 'SYNTHETIC_REFUSAL', message: 'Refused', details: { files: ['a.txt'] } },
    });
    expect((await store.get(scope, record.id)).failure).toEqual(failed.failure);
    expect(failed.failure?.details).toEqual({ files: ['a.txt'] });
  });

  it('still loads a failed record written before failures kept details', async () => {
    const { state, store } = await fixture();
    const { record } = await store.submit(scope, request);
    const legacy: JobRecord = {
      ...record,
      revision: record.revision + 1,
      status: 'failed',
      failure: { code: 'LEGACY_FAILURE', message: 'Recorded before #327' },
    };
    await writeAuthenticatedRecord(state, legacy);
    const reopened = await JobStore.create(state);
    const loaded = await reopened.get(scope, record.id);
    expect(loaded.status).toBe('failed');
    expect(loaded.failure).toEqual({ code: 'LEGACY_FAILURE', message: 'Recorded before #327' });
    expect(loaded.failure).not.toHaveProperty('details');
  });
});
