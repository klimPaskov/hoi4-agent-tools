import { spawnSync } from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import { describe, expect, it } from 'vitest';

/**
 * The Rust server embeds the tool list, schemas and texts of the TypeScript server
 * (`engine/crates/server/fixtures/node-surface.json`). A change of a tool here needs a new
 * recording: `npx tsx scripts/export-node-surface.ts`.
 */
describe('the recorded surface of the Rust server', () => {
  it('is the surface of the TypeScript server', () => {
    const projectRoot = path.resolve(import.meta.dirname, '..', '..');
    const checked = spawnSync(
      process.execPath,
      [
        path.join(projectRoot, 'node_modules', 'tsx', 'dist', 'cli.mjs'),
        path.join(projectRoot, 'scripts', 'export-node-surface.ts'),
        '--check',
      ],
      { cwd: projectRoot, encoding: 'utf8', windowsHide: true },
    );
    expect(checked.stderr).toContain('matches the Node server');
    expect(checked.status).toBe(0);
  }, 300_000);
});
