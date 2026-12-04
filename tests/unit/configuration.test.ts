import { realpathSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_SCAN_MAX_BYTES,
  DEFAULT_SCAN_MAX_FILE_BYTES,
  DEFAULT_SCAN_MAX_FILES,
  HTTP_MAX_BODY_BYTES,
  loadConfiguration,
  serverConfigurationSchema,
  workspaceRegistrationSchema,
} from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import {
  automaticConfiguration,
  configurationPath,
  createEngine,
  defaultConfigurationPath,
  withWorkingFolderMod,
} from '../../src/hoi4_agent_tools/runtime.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { TransactionManager } from '../../src/hoi4_agent_tools/core/transactions.js';

const temporaryRoots: string[] = [];
const originalConfigPath = process.env.HOI4_AGENT_CONFIG;

afterEach(async () => {
  if (originalConfigPath === undefined) delete process.env.HOI4_AGENT_CONFIG;
  else process.env.HOI4_AGENT_CONFIG = originalConfigPath;
  await Promise.all(
    temporaryRoots.splice(0).map((root) => rm(root, { recursive: true, force: true })),
  );
});

async function configurationFile(value: unknown, raw = false): Promise<string> {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-configuration-test-'));
  temporaryRoots.push(root);
  const filePath = path.join(root, 'config.json');
  await writeFile(filePath, raw ? String(value) : `${JSON.stringify(value, null, 2)}\n`, 'utf8');
  return filePath;
}

const workspace = {
  id: 'fixture',
  name: 'Fixture workspace',
  root: 'C:/fixture',
};

describe('configuration loading and path selection', () => {
  it('defaults to large-mod scan ceilings without per-project setup', () => {
    const configuration = serverConfigurationSchema.parse({ version: 1 });
    expect(configuration.scanMaxFiles).toBe(DEFAULT_SCAN_MAX_FILES);
    expect(configuration.scanMaxBytes).toBe(DEFAULT_SCAN_MAX_BYTES);
    expect(configuration.scanMaxFileBytes).toBe(DEFAULT_SCAN_MAX_FILE_BYTES);
  });

  it('builds an immediate local configuration from the MCP working directory', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-automatic-configuration-'));
    temporaryRoots.push(root);
    const modRoot = path.join(root, 'my_mod');
    await mkdir(path.join(modRoot, 'common'), { recursive: true });
    await writeFile(path.join(modRoot, 'descriptor.mod'), 'name="My Mod"\n', 'utf8');

    const configuration = await automaticConfiguration(path.join(modRoot, 'common'));

    expect(configuration.workspaces).toHaveLength(1);
    expect(configuration.workspaces[0]).toMatchObject({
      id: 'auto_my_mod',
      name: 'my_mod',
      root: modRoot,
      kind: 'mod',
    });
    expect(configuration.serverStateRoot).toBeTruthy();
    expect(configuration.workspaceStorageRoot).toBeTruthy();
  });

  it.each(['common/national_focus', 'events', 'localisation', 'interface', 'map'])(
    'finds a descriptor-less mod containing only %s',
    async (contentPath) => {
      const root = await mkdtemp(path.join(tmpdir(), 'hoi4-sparse-mod-'));
      temporaryRoots.push(root);
      const modRoot = path.join(root, 'sparse_mod');
      const nestedContentRoot = path.join(modRoot, contentPath);
      await mkdir(nestedContentRoot, { recursive: true });
      if (contentPath !== 'common/national_focus') {
        const extension = contentPath.startsWith('localisation')
          ? '.yml'
          : contentPath === 'interface'
            ? '.gui'
            : contentPath === 'map'
              ? '.csv'
              : '.txt';
        await writeFile(
          path.join(nestedContentRoot, `sparse_fixture${extension}`),
          'fixture\n',
          'utf8',
        );
      }

      const configuration = await automaticConfiguration(nestedContentRoot);

      expect(configuration.workspaces).toHaveLength(1);
      expect(configuration.workspaces[0]).toMatchObject({
        id: 'auto_sparse_mod',
        root: modRoot,
        kind: 'mod',
      });
    },
  );

  it('does not treat an installed game root as an automatic writable mod', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-game-root-'));
    temporaryRoots.push(root);
    const gameRoot = path.join(root, 'Hearts of Iron IV');
    await mkdir(path.join(gameRoot, 'common'), { recursive: true });
    await writeFile(path.join(gameRoot, 'hoi4.exe'), 'game marker\n', 'utf8');

    await expect(automaticConfiguration(path.join(gameRoot, 'common'))).rejects.toMatchObject({
      code: 'AUTO_MOD_ROOT_NOT_FOUND',
    });
  });

  it('starts with no workspace outside a mod when asked, so documentation still answers', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-no-mod-'));
    temporaryRoots.push(root);
    // A game marker ends the upward search, so no parent folder can be taken for a mod.
    await writeFile(path.join(root, 'hoi4.exe'), 'game marker\n', 'utf8');
    const start = path.join(root, 'home');
    await mkdir(start, { recursive: true });

    await expect(automaticConfiguration(start)).rejects.toMatchObject({
      code: 'AUTO_MOD_ROOT_NOT_FOUND',
    });
    const configuration = await automaticConfiguration(start, { allowNoMod: true });
    expect(configuration.workspaces).toEqual([]);
    expect(configuration.serverStateRoot).toBeDefined();
    const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
    expect(engine.resolver.list()).toEqual([]);
  });

  it('scans a sparse mod through the shared engine without a descriptor or game root', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-sparse-engine-'));
    temporaryRoots.push(root);
    const modRoot = path.join(root, 'focus_only');
    const focusPath = path.join(modRoot, 'common', 'national_focus', 'focus_only.txt');
    await mkdir(path.dirname(focusPath), { recursive: true });
    await writeFile(
      focusPath,
      'focus_tree = { id = focus_only focus = { id = focus_only_root x = 0 y = 0 cost = 1 } }\n',
      'utf8',
    );
    const automatic = await automaticConfiguration(path.dirname(focusPath));
    const configuration = serverConfigurationSchema.parse({
      ...automatic,
      serverStateRoot: path.join(root, 'state'),
      workspaceStorageRoot: path.join(root, 'storage'),
    });
    const resolver = await WorkspaceResolver.create(configuration);
    const engine = new CoreEngine(resolver);
    const snapshot = await engine.scan('auto_focus_only');

    expect(snapshot.files.map(({ relativePath }) => relativePath)).toContain(
      'common/national_focus/focus_only.txt',
    );
    expect(snapshot.index.findAll('focus_tree').map(({ id }) => id)).toContain('focus_only');
  });

  it('accepts only exact non-opaque HTTP(S) origins', () => {
    for (const origin of [
      'file:///tmp/agent',
      'data:text/plain,agent',
      'https://user:secret@agent.example.test',
      'https://agent.example.test/path',
      'https://agent.example.test/?query=yes',
      'https://agent.example.test/#fragment',
    ]) {
      expect(
        serverConfigurationSchema.safeParse({
          version: 1,
          http: { allowedOrigins: [origin] },
        }).success,
        origin,
      ).toBe(false);
    }
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        http: { allowedOrigins: ['http://127.0.0.1:3210', 'https://agent.example.test'] },
      }).success,
    ).toBe(true);
  });

  it('separates accepted HTTP requests from expensive tool execution capacity', () => {
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        http: { maxConcurrentRequests: 1025 },
      }).success,
    ).toBe(false);
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        http: { maxConcurrentRequests: 2, maxBodyBytes: HTTP_MAX_BODY_BYTES + 1 },
      }).success,
    ).toBe(false);
    const maximum = serverConfigurationSchema.safeParse({
      version: 1,
      http: { maxConcurrentRequests: 128, maxBodyBytes: HTTP_MAX_BODY_BYTES },
    });
    expect(maximum.success).toBe(true);
    if (maximum.success) {
      expect(maximum.data.http.maxBodyBytes).toBe(HTTP_MAX_BODY_BYTES);
      expect(maximum.data.maxConcurrentTools).toBe(2);
      expect(maximum.data.http.maxConcurrentRequests).toBe(128);
      expect(maximum.data.http.maxConnections).toBeGreaterThan(
        maximum.data.http.maxConcurrentRequests + maximum.data.http.maxEventStreams + 16,
      );
    }
  });

  it('requires isolated state for writable mods and bounds collections', () => {
    expect(
      serverConfigurationSchema.safeParse({ version: 1, writePolicy: 'transactions' }).success,
    ).toBe(false);
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        serverStateRoot: 'relative/server-state',
        modRoots: [path.resolve('mods')],
      }).success,
    ).toBe(false);
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        workspaces: [workspace],
      }).success,
    ).toBe(false);
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        registrationRoots: Array.from({ length: 17 }, (_, index) => `/root-${index}`),
      }).success,
    ).toBe(false);
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        serverStateRoot: path.resolve('server-state'),
        modRoots: Array.from({ length: 17 }, (_, index) => `/mods-${index}`),
      }).success,
    ).toBe(false);
    expect(
      workspaceRegistrationSchema.safeParse({
        ...workspace,
        dependencyRoots: Array.from({ length: 17 }, (_, index) => `C:/dependency-${index}`),
      }).success,
    ).toBe(false);
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        workspaces: Array.from({ length: 1_001 }, (_, index) => ({
          id: `workspace-${index}`,
          name: `Workspace ${index}`,
          root: `C:/workspace-${index}`,
        })),
      }).success,
    ).toBe(false);
  });

  it('makes automatic mod-root discovery writable by default and requires isolated state', () => {
    expect(
      serverConfigurationSchema.safeParse({
        version: 1,
        modRoots: [path.resolve('mods')],
      }).success,
    ).toBe(false);
    const automatic = serverConfigurationSchema.safeParse({
      version: 1,
      serverStateRoot: path.resolve('server-state'),
      modRoots: [path.resolve('mods')],
      gameRoot: path.resolve('game'),
      workspaceStorageRoot: path.resolve('workspace-storage'),
    });
    expect(automatic.success).toBe(true);
    if (automatic.success) expect(automatic.data.modRoots).toEqual([path.resolve('mods')]);
  });

  it('loads defaults and validates known static-token and OAuth-principal grants', async () => {
    const filePath = await configurationFile({
      version: 1,
      serverStateRoot: path.resolve('server-state'),
      workspaces: [workspace],
      http: {
        tokens: [
          {
            principal: 'static-user',
            tokenEnv: 'HOI4_TEST_TOKEN',
            workspaceIds: ['fixture'],
          },
        ],
        principals: [{ principal: 'oauth-user', workspaceIds: ['fixture'] }],
      },
    });

    await expect(loadConfiguration(filePath)).resolves.toMatchObject({
      modRoots: [],
      workspaces: [expect.objectContaining({ id: 'fixture' })],
      http: {
        tokens: [expect.objectContaining({ principal: 'static-user', allowDiscoveredMods: false })],
        principals: [
          expect.objectContaining({ principal: 'oauth-user', allowDiscoveredMods: false }),
        ],
      },
    });
  });

  it('rejects unreadable, malformed, and schema-invalid configuration files', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-missing-configuration-'));
    temporaryRoots.push(root);
    await expect(loadConfiguration(path.join(root, 'missing.json'))).rejects.toMatchObject({
      code: 'CONFIG_READ_FAILED',
    });

    const malformed = await configurationFile('{not-json', true);
    await expect(loadConfiguration(malformed)).rejects.toMatchObject({
      code: 'CONFIG_READ_FAILED',
    });

    const invalid = await configurationFile({ version: 2 });
    await expect(loadConfiguration(invalid)).rejects.toMatchObject({ code: 'CONFIG_INVALID' });
  });

  it('rejects duplicate workspaces and unknown token or principal grants', async () => {
    const duplicate = await configurationFile({
      version: 1,
      serverStateRoot: path.resolve('server-state'),
      workspaces: [workspace, { ...workspace, name: 'Duplicate fixture' }],
    });
    await expect(loadConfiguration(duplicate)).rejects.toMatchObject({
      code: 'CONFIG_DUPLICATE_WORKSPACE',
    });

    const unknownToken = await configurationFile({
      version: 1,
      serverStateRoot: path.resolve('server-state'),
      workspaces: [workspace],
      http: {
        tokens: [
          {
            principal: 'static-user',
            tokenEnv: 'HOI4_TEST_TOKEN',
            workspaceIds: ['missing'],
          },
        ],
      },
    });
    await expect(loadConfiguration(unknownToken)).rejects.toMatchObject({
      code: 'CONFIG_UNKNOWN_WORKSPACE_GRANT',
      details: { principal: 'static-user', workspaceIds: ['missing'] },
    });

    const unknownPrincipal = await configurationFile({
      version: 1,
      serverStateRoot: path.resolve('server-state'),
      workspaces: [workspace],
      http: {
        principals: [{ principal: 'oauth-user', workspaceIds: ['missing'] }],
      },
    });
    await expect(loadConfiguration(unknownPrincipal)).rejects.toMatchObject({
      code: 'CONFIG_UNKNOWN_WORKSPACE_GRANT',
      details: { principal: 'oauth-user', workspaceIds: ['missing'] },
    });
  });

  it('rejects ambiguous static-token and OAuth principal identities', () => {
    const token = (principal: string, tokenEnv: string) => ({
      principal,
      tokenEnv,
      workspaceIds: ['fixture'],
    });
    expect(() =>
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.resolve('server-state'),
        workspaces: [workspace],
        http: { tokens: [token('duplicate', 'TOKEN_ONE'), token('duplicate', 'TOKEN_TWO')] },
      }),
    ).toThrow(/principals must be unique/iu);
    expect(() =>
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.resolve('server-state'),
        workspaces: [workspace],
        http: { tokens: [token('one', 'SHARED_TOKEN'), token('two', 'SHARED_TOKEN')] },
      }),
    ).toThrow(/environment names must be unique/iu);
    expect(() =>
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.resolve('server-state'),
        workspaces: [workspace],
        http: {
          principals: [
            { principal: 'duplicate', workspaceIds: ['fixture'] },
            { principal: 'duplicate', workspaceIds: ['fixture'] },
          ],
        },
      }),
    ).toThrow(/OAuth principals must be unique/iu);
    expect(() =>
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.resolve('server-state'),
        workspaces: [workspace],
        http: {
          tokens: [token('shared-user', 'SHARED_USER_TOKEN')],
          principals: [{ principal: 'shared-user', workspaceIds: ['fixture'] }],
        },
      }),
    ).toThrow(/namespaces must be disjoint/iu);
    expect(() =>
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.resolve('server-state'),
        workspaces: [workspace],
        http: {
          tokens: [token('static-user', 'STATIC_USER_TOKEN')],
          oauth: {
            issuer: 'https://identity.example.test/',
            jwksUri: 'https://identity.example.test/.well-known/jwks.json',
            audience: 'hoi4-agent-tools',
            authorizationServers: ['https://identity.example.test/'],
          },
        },
      }),
    ).toThrow(/mutually exclusive/iu);
  });

  it('rejects simultaneous legacy and structured dependency registration', () => {
    expect(() =>
      workspaceRegistrationSchema.parse({
        ...workspace,
        dependencyRoots: ['C:/legacy-dependency'],
        dependencies: [{ root: 'C:/structured-dependency' }],
      }),
    ).toThrowError(/not both/iu);
  });

  it('prefers an explicit config path and rejects missing option values', () => {
    expect(configurationPath(['--config', './fixture.json'])).toBe(path.resolve('./fixture.json'));
    expect(() => configurationPath(['--config'])).toThrowError(
      expect.objectContaining({ code: 'CONFIG_ARGUMENT_MISSING' }),
    );
    expect(() => configurationPath(['--config', '--other'])).toThrowError(
      expect.objectContaining({ code: 'CONFIG_ARGUMENT_MISSING' }),
    );
  });

  it('uses the environment or home default and creates an engine from the default argument', async () => {
    const filePath = await configurationFile({ version: 1 });
    process.env.HOI4_AGENT_CONFIG = filePath;
    expect(configurationPath([])).toBe(path.resolve(filePath));
    const engine = await createEngine();
    expect(engine.resolver.list()).toEqual([]);

    delete process.env.HOI4_AGENT_CONFIG;
    expect(configurationPath([])).toBe(defaultConfigurationPath());
  });

  async function blockedRecovery() {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-startup-recovery-'));
    temporaryRoots.push(root);
    const modRoot = path.join(root, 'mod');
    await mkdir(path.join(modRoot, 'common'), { recursive: true });
    const filePath = await configurationFile({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [{ id: 'fixture', name: 'Fixture', root: modRoot }],
    });
    let release: () => void = () => undefined;
    const blocker = new Promise<void>((resolve) => {
      release = resolve;
    });
    const recover = vi
      .spyOn(TransactionManager.prototype, 'recover')
      .mockImplementation(async () => {
        await blocker;
        return [];
      });
    return { filePath, recover, release };
  }

  it('returns before journal recovery finishes when recovery runs in the background', async () => {
    const { filePath, recover, release } = await blockedRecovery();
    try {
      const engine = await createEngine(filePath, { recovery: 'background' });
      expect(recover).toHaveBeenCalledWith('fixture');
      let recovered = false;
      void engine.recovered().then(() => {
        recovered = true;
      });
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(recovered).toBe(false);
      release();
      await engine.recovered();
      expect(recovered).toBe(true);
    } finally {
      recover.mockRestore();
    }
  });

  it('still waits for journal recovery by default', async () => {
    const { filePath, recover, release } = await blockedRecovery();
    try {
      let created = false;
      const creation = createEngine(filePath).then((engine) => {
        created = true;
        return engine;
      });
      // Configuration loading runs first; on a loaded runner it takes longer than any fixed wait.
      await vi.waitFor(() => expect(recover).toHaveBeenCalledWith('fixture'), {
        timeout: 10_000,
      });
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(created).toBe(false);
      release();
      await creation;
      expect(created).toBe(true);
    } finally {
      recover.mockRestore();
    }
  });
});

describe('the working folder mod (#333, D-176)', () => {
  afterEach(async () => {
    vi.restoreAllMocks();
    vi.unstubAllEnvs();
    await Promise.all(
      temporaryRoots.splice(0).map((root) => rm(root, { recursive: true, force: true })),
    );
  });

  async function newMod(parent: string, name: string) {
    const modRoot = path.join(parent, name);
    await mkdir(path.join(modRoot, 'common', 'national_focus'), { recursive: true });
    await writeFile(path.join(modRoot, 'descriptor.mod'), `name="${name}"\n`, 'utf8');
    await writeFile(
      path.join(modRoot, 'common', 'national_focus', `${name}.txt`),
      `focus_tree = { id = ${name} focus = { id = ${name}_root x = 0 y = 0 cost = 1 } }\n`,
      'utf8',
    );
    return modRoot;
  }

  /** A configuration with two discovered mods, so no single-mod fallback can answer for us. */
  async function scratch(withStorage = true) {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-working-folder-'));
    temporaryRoots.push(root);
    const home = path.join(root, 'home');
    await mkdir(home, { recursive: true });
    for (const name of ['HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA']) vi.stubEnv(name, home);
    for (const name of ['XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_STATE_HOME', 'XDG_CACHE_HOME'])
      vi.stubEnv(name, path.join(home, name.toLowerCase()));
    vi.stubEnv('HOI4_GAME_ROOT', '');
    const configuredRoot = path.join(root, 'configured_roots');
    await newMod(configuredRoot, 'other_mod');
    await newMod(configuredRoot, 'second_mod');
    const filePath = await configurationFile({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      ...(withStorage ? { workspaceStorageRoot: path.join(root, 'storage') } : {}),
      modRoots: [configuredRoot],
    });
    return {
      root,
      configuredRoot,
      filePath,
      configurationBefore: await readFile(filePath, 'utf8'),
    };
  }

  async function startIn(filePath: string, cwd: string, workingFolderMod = true) {
    vi.spyOn(process, 'cwd').mockReturnValue(cwd);
    const engine = await createEngine(filePath, { workingFolderMod });
    await engine.recovered();
    return engine;
  }

  const ids = (engine: CoreEngine) => engine.resolver.list().map((workspace) => workspace.id);

  it('answers for a new mod outside modRoots, keeps the configured ones listed, and writes no configuration', async () => {
    const { root, filePath, configurationBefore } = await scratch();
    const fresh = await newMod(path.join(root, 'elsewhere'), 'fresh_mod');
    const baseline = ids(await startIn(filePath, path.join(root, 'elsewhere'), false));
    expect(baseline).toHaveLength(2);

    const engine = await startIn(filePath, fresh);
    expect(ids(engine)).toEqual([...baseline, 'auto_fresh_mod'].sort());
    const current = engine.resolver.resolveCurrentWorkspaceId();
    expect(current).toBe('auto_fresh_mod');
    // A real tool path: the shared engine scans the new mod, not a configured one.
    const snapshot = await engine.scan(current);
    expect(snapshot.files.map(({ relativePath }) => relativePath)).toContain(
      'common/national_focus/fresh_mod.txt',
    );
    expect(await readFile(filePath, 'utf8')).toBe(configurationBefore);
  });

  it('leaves configured workspaces and their storage alone when the configuration has no storage root', async () => {
    const { root, filePath } = await scratch(false);
    const fresh = await newMod(path.join(root, 'elsewhere'), 'fresh_mod');
    const before = await startIn(filePath, path.join(root, 'elsewhere'), false);
    const engine = await startIn(filePath, fresh);
    for (const workspace of before.resolver.list()) {
      const same = engine.resolver.get(workspace.id);
      expect(same.artifactRoot).toBe(workspace.artifactRoot);
      expect(same.cacheRoot).toBe(workspace.cacheRoot);
    }
    expect(engine.resolver.config().workspaceStorageRoot).toBeUndefined();
    // The extra workspace uses the same default as a configured one: inside its own mod.
    // Compare canonical paths: a temporary folder may be given by its 8.3 short name.
    expect(
      engine.resolver.get('auto_fresh_mod').artifactRoot.startsWith(realpathSync.native(fresh)),
    ).toBe(true);
  });

  it('changes nothing when the working folder is not a mod', async () => {
    const { root, filePath } = await scratch();
    const plain = path.join(root, 'notes');
    await mkdir(plain, { recursive: true });
    const expected = ids(await startIn(filePath, plain, false));
    const engine = await startIn(filePath, plain);
    expect(ids(engine)).toEqual(expected);
    // Two mods and no default: the working folder names none.
    expect(() => engine.resolver.resolveCurrentWorkspaceId()).toThrow(
      expect.objectContaining({ code: 'WORKSPACE_CONTEXT_REQUIRED' }),
    );
    const configuration = await loadConfiguration(filePath);
    expect(await withWorkingFolderMod(configuration, plain)).toBe(configuration);
  });

  it('adds no duplicate for a mod below a configured root, nor for a root that is itself the mod', async () => {
    const { configuredRoot, filePath } = await scratch();
    const baseline = ids(await startIn(filePath, configuredRoot, false));
    const engine = await startIn(filePath, path.join(configuredRoot, 'other_mod'));
    expect(ids(engine)).toEqual(baseline);
    expect(engine.resolver.resolveCurrentWorkspaceId()).toBe(
      engine.resolver.list().find(({ name }) => name === 'other_mod')!.id,
    );
    // A mod root that is the mod would overlap its own discovered children, so it is left alone.
    await writeFile(path.join(configuredRoot, 'descriptor.mod'), 'name="root"\n', 'utf8');
    const configuration = await loadConfiguration(filePath);
    const written: string[] = [];
    vi.spyOn(process.stderr, 'write').mockImplementation((chunk: string | Uint8Array) => {
      written.push(String(chunk));
      return true;
    });
    expect(await withWorkingFolderMod(configuration, configuredRoot)).toBe(configuration);
    // The user is told why, so they can fix the configuration.
    expect(written.join('')).toContain('working_folder_mod_skipped');
    expect(ids(await startIn(filePath, configuredRoot))).toEqual(baseline);
  });

  it('serves a mod in a hidden folder below a mod root, which discovery skips', async () => {
    const { configuredRoot, filePath } = await scratch();
    const hidden = await newMod(path.join(configuredRoot, '.hidden'), 'hidden_mod');
    const engine = await startIn(filePath, hidden);
    expect(ids(engine)).toContain('auto_hidden_mod');
    expect(engine.resolver.resolveCurrentWorkspaceId()).toBe('auto_hidden_mod');
  });

  it('finds the working folder mod through a junction or symlink, not another mod', async () => {
    const { root, filePath } = await scratch();
    const fresh = await newMod(path.join(root, 'elsewhere'), 'fresh_mod');
    const link = path.join(root, 'link_to_fresh');
    await symlink(fresh, link, 'junction');
    const engine = await startIn(filePath, link);
    expect(engine.resolver.resolveCurrentWorkspaceId()).toBe('auto_fresh_mod');
  });

  it.skipIf(process.platform !== 'win32')(
    'finds the mod when the working folder is given by its 8.3 short name',
    async () => {
      const { configuredRoot, filePath } = await scratch();
      const long = path.join(configuredRoot, 'other_mod');
      // The short form of the folder, as a CI runner's temporary folder has (RUNNER~1).
      const { execFileSync } = await import('node:child_process');
      // Verbatim arguments: Node's quoting would hand cmd a quoted, relative-looking path.
      // A named variable, because @types/node lacks windowsVerbatimArguments on ExecFileSyncOptions.
      const verbatim = { encoding: 'utf8', windowsVerbatimArguments: true } as const;
      const short = execFileSync(
        'cmd.exe',
        ['/d', '/c', `for %I in ("${long}") do @echo %~sI`],
        verbatim,
      ).trim();
      // Short names can be switched off on a volume; then there is nothing to test.
      if (
        !path.isAbsolute(short) ||
        short.toLowerCase() === long.toLowerCase() ||
        !short.includes('~')
      )
        return;
      const engine = await startIn(filePath, short);
      expect(engine.resolver.resolveCurrentWorkspaceId()).toBe(
        engine.resolver.list().find(({ name }) => name === 'other_mod')!.id,
      );
    },
  );

  it('does not add the working folder when the option is off', async () => {
    const { root, filePath } = await scratch();
    const fresh = await newMod(path.join(root, 'elsewhere'), 'fresh_mod');
    const engine = await startIn(filePath, fresh, false);
    expect(ids(engine)).not.toContain('auto_fresh_mod');
  });

  it('serves the configuration unchanged when the extra workspace cannot be registered', async () => {
    const { root, filePath } = await scratch();
    const fresh = await newMod(path.join(root, 'elsewhere'), 'fresh_mod');
    const configuration = await loadConfiguration(filePath);
    // The registration limit makes the schema refuse one more workspace.
    const full = {
      ...configuration,
      workspaces: Array.from({ length: 1_000 }, (_, index) => ({
        id: `w${index}`,
        name: 'w',
        root: path.join(root, 'nowhere', `w${index}`),
        kind: 'mod' as const,
      })),
    };
    const written: string[] = [];
    vi.spyOn(process.stderr, 'write').mockImplementation((chunk: string | Uint8Array) => {
      written.push(String(chunk));
      return true;
    });
    expect(await withWorkingFolderMod(full as never, fresh)).toBe(full);
    expect(written.join('')).toContain('working_folder_mod_not_added');
  });
});
