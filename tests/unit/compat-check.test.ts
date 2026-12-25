import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import {
  checkCompatibility,
  resolveCompatMod,
} from '../../src/hoi4_agent_tools/reference/compat.js';
import { compatCheckRequestSchema } from '../../src/hoi4_agent_tools/schemas/compat.js';

const cleanup: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const action of cleanup.splice(0)) await action();
});

async function scratch(): Promise<string> {
  // The canonical path: a CI runner's temporary folder can be named by its 8.3 short form, which
  // the containment checks (they compare canonical paths) would take for a different folder.
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'hoi4-compat-')));
  cleanup.push(() => rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }));
  return root;
}

async function write(root: string, relative: string, text: string): Promise<void> {
  const file = path.join(root, ...relative.split('/'));
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, text);
}

describe('compat_check request', () => {
  it('needs other for mod and refuses it for patch', () => {
    expect(compatCheckRequestSchema.safeParse({ mode: 'playset' }).success).toBe(false);
    expect(compatCheckRequestSchema.safeParse({ mode: 'playset', playset: [] }).success).toBe(
      false,
    );
    expect(
      compatCheckRequestSchema.safeParse({ mode: 'mod', other: 'x', playset: ['y'] }).success,
    ).toBe(false);
    expect(compatCheckRequestSchema.safeParse({ mode: 'playset', playset: ['y'] }).success).toBe(
      true,
    );
    expect(compatCheckRequestSchema.safeParse({ mode: 'mod' }).success).toBe(false);
    expect(compatCheckRequestSchema.safeParse({ mode: 'patch', other: 'x' }).success).toBe(false);
    expect(compatCheckRequestSchema.safeParse({ mode: 'mod', other: 'x', from: '1' }).success).toBe(
      false,
    );
    expect(compatCheckRequestSchema.safeParse({ mode: 'mod', other: 'x', extra: 1 }).success).toBe(
      false,
    );
    expect(compatCheckRequestSchema.parse({ mode: 'patch' }).limit).toBe(10);
    expect(compatCheckRequestSchema.safeParse({ mode: 'patch', limit: 51 }).success).toBe(false);
  });
});

async function pair(extra: Record<string, unknown> = {}) {
  const root = await scratch();
  const a = path.join(root, 'alpha');
  const b = path.join(root, 'beta');
  const c = path.join(root, 'gamma');
  const game = path.join(root, 'steamapps', 'common', 'Hearts of Iron IV');
  const workshop = path.join(root, 'steamapps', 'workshop', 'content', '394360');
  await Promise.all([a, b, c, game].map((dir) => mkdir(dir, { recursive: true })));
  await write(workshop, '123/descriptor.mod', 'name="Workshop Parent"\n');
  await write(root, 'elsewhere/descriptor.mod', 'name="Elsewhere"\n');
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [
        { id: 'alpha', name: 'Alpha', root: a, gameRoot: game, includeGameDlc: false },
        { id: 'beta', name: 'Beta', root: b },
        { id: 'gamma', name: 'Gamma', root: c },
      ],
      http: {
        principals: [
          { principal: 'only-alpha', workspaceIds: ['alpha'], allowDiscoveredMods: false },
        ],
      },
      ...extra,
    }),
  );
  return { root, resolver, engine: new CoreEngine(resolver), workshop };
}

describe('which mods compat_check may read', () => {
  it('reads an unregistered Workshop mod by number and by folder', async () => {
    const { engine, resolver, workshop } = await pair();
    const folder = path.join(workshop, '123');
    for (const other of ['123', folder])
      await expect(resolveCompatMod(engine, resolver.get('alpha'), other)).resolves.toEqual({
        id: '123',
        name: 'Workshop Parent',
        modRoot: folder,
        dependencyRoots: [],
      });
  });

  it('refuses a folder outside the readable roots and an unknown name', async () => {
    const { engine, resolver, root } = await pair();
    await expect(
      resolveCompatMod(engine, resolver.get('alpha'), path.join(root, 'elsewhere')),
    ).rejects.toMatchObject({ code: 'COMPAT_OTHER_OUTSIDE_ROOTS' });
    await expect(
      resolveCompatMod(engine, resolver.get('alpha'), 'nonexistent_mod'),
    ).rejects.toMatchObject({ code: 'WORKSPACE_NOT_REGISTERED' });
  });

  it('gives a remote principal registered workspaces only', async () => {
    const { engine, resolver, workshop } = await pair();
    const alpha = resolver.get('alpha');
    await expect(resolveCompatMod(engine, alpha, 'beta', 'only-alpha')).rejects.toMatchObject({
      code: 'WORKSPACE_INACCESSIBLE',
    });
    await expect(resolveCompatMod(engine, alpha, '123', 'only-alpha')).rejects.toMatchObject({
      code: 'WORKSPACE_INACCESSIBLE',
    });
    await expect(
      resolveCompatMod(engine, alpha, path.join(workshop, '123'), 'only-alpha'),
    ).rejects.toMatchObject({ code: 'WORKSPACE_NOT_REGISTERED' });
  });

  it('refuses the mod itself and a mod listed twice before the engine runs', async () => {
    const { engine, resolver } = await pair();
    await expect(
      checkCompatibility(
        engine,
        resolver.get('alpha'),
        compatCheckRequestSchema.parse({ mode: 'mod', other: 'alpha' }),
      ),
    ).rejects.toMatchObject({ code: 'COMPAT_OTHER_IS_SELF' });
    await expect(
      checkCompatibility(
        engine,
        resolver.get('alpha'),
        compatCheckRequestSchema.parse({ mode: 'playset', playset: ['beta', 'beta'] }),
      ),
    ).rejects.toMatchObject({ code: 'COMPAT_PLAYSET_DUPLICATE' });
  });
});
