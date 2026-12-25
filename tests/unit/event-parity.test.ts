import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

/**
 * Runs `scripts/event-parity.ts` on its synthetic sources: the engine's event fragments, graph
 * and `event.inspect` answers (every mode, refusals included) against the TypeScript ones
 * (ADR 0089). Needs a built engine (`tests/helpers/engine-binary.ts`).
 */
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

describe('event analysis on the engine', () => {
  it('answers what the TypeScript analysis answers', () => {
    const run = spawnSync(process.execPath, ['--import', 'tsx', 'scripts/event-parity.ts'], {
      cwd: root,
      encoding: 'utf8',
      timeout: 600_000,
    });
    expect(run.status, `${run.stdout}\n${run.stderr}`).toBe(0);
    expect(run.stdout).toContain(', 0 differ, 0 engine failures');
  }, 600_000);
});
