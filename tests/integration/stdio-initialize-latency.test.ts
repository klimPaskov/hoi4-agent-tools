import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { describe, expect, it } from 'vitest';

/**
 * `initialize` must not wait for the rendering libraries or the tool implementations. On a cold
 * or loaded Windows machine the stdio server took about 14 s to answer because every tool
 * module, `sharp` with its native image library and `fontkit` were loaded before the first
 * message was read, and Claude Code showed the server as failed. Those load on the first call
 * that needs them now.
 */

const projectRoot = path.resolve(import.meta.dirname, '../..');
const sourceRoot = path.join(projectRoot, 'src');
const builtEntry = path.join(projectRoot, 'dist', 'bin', 'stdio.js');

/** Static (not dynamic) imports of a module, with relative paths resolved to source files. */
async function staticImports(file: string): Promise<{ relative: string[]; packages: string[] }> {
  const source = await readFile(file, 'utf8');
  const relative: string[] = [];
  const packages: string[] = [];
  const pattern = /^(?:import|export)\s(?!type\s)[^'"]*?from\s+'([^']+)'|^import\s+'([^']+)'/gm;
  for (const match of source.matchAll(pattern)) {
    const specifier = match[1] ?? match[2];
    if (specifier === undefined) continue;
    if (specifier.startsWith('.')) {
      relative.push(path.resolve(path.dirname(file), specifier.replace(/\.js$/, '.ts')));
    } else packages.push(specifier);
  }
  return { relative, packages };
}

describe('the stdio entry answers initialize without loading the heavy modules', () => {
  it('does not import the renderers, sharp or fontkit statically', async () => {
    const seen = new Set<string>();
    const packages = new Set<string>();
    const queue = ['stdio.ts', 'node-part.ts'].map((name) => path.join(sourceRoot, 'bin', name));
    while (queue.length > 0) {
      const file = queue.pop();
      if (file === undefined || seen.has(file)) continue;
      seen.add(file);
      const found = await staticImports(file);
      for (const name of found.packages) packages.add(name);
      queue.push(...found.relative);
    }
    expect(
      [...packages].filter((name) => ['sharp', 'fontkit', 'tesseract.js'].includes(name)),
    ).toEqual([]);
    const heavy = [...seen]
      .map((file) => path.relative(sourceRoot, file).replaceAll(path.sep, '/'))
      .filter((file) => /(^|\/)(render|tool-operations|renderer|assets)\.ts$/.test(file));
    expect(heavy).toEqual([]);
  });

  it.skipIf(!existsSync(builtEntry))(
    'answers initialize from the built entry within the bound',
    async () => {
      const root = await mkdtemp(path.join(tmpdir(), 'hoi4-init-latency-'));
      try {
        const mod = path.join(root, 'mod');
        await mkdir(path.join(mod, 'common', 'national_focus'), { recursive: true });
        await writeFile(path.join(mod, 'descriptor.mod'), 'name="Latency"\n');
        const config = path.join(root, 'config.json');
        await writeFile(
          config,
          JSON.stringify({
            version: 1,
            serverStateRoot: path.join(root, 'state'),
            workspaces: [{ id: 'latency', name: 'Latency', root: mod }],
          }),
        );
        const started = performance.now();
        const child = spawn(process.execPath, [builtEntry], {
          cwd: root,
          env: { ...process.env, HOI4_AGENT_CONFIG: config },
          stdio: ['pipe', 'pipe', 'ignore'],
          windowsHide: true,
        });
        const elapsed = await new Promise<number>((resolve, reject) => {
          const timeout = setTimeout(() => reject(new Error('initialize timed out')), 30_000);
          let text = '';
          child.stdout.on('data', (chunk: Buffer) => {
            text += chunk.toString('utf8');
            if (!text.includes('"id":1')) return;
            clearTimeout(timeout);
            resolve(performance.now() - started);
          });
          child.on('error', reject);
          child.stdin.write(
            `${JSON.stringify({
              jsonrpc: '2.0',
              id: 1,
              method: 'initialize',
              params: {
                protocolVersion: '2025-11-25',
                capabilities: {},
                clientInfo: { name: 'latency', version: '1' },
              },
            })}\n`,
          );
        }).finally(() => child.kill());
        // Generous for shared CI runners: it was 14 s on a loaded Windows machine before the
        // heavy modules moved out of the startup path, and well under 2 s after.
        expect(elapsed).toBeLessThan(process.platform === 'linux' ? 3_000 : 5_000);
      } finally {
        await rm(root, { recursive: true, force: true, maxRetries: 10 });
      }
    },
    60_000,
  );
});
