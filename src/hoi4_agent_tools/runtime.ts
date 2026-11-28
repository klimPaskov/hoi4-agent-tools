import { lstat, readdir, stat } from 'node:fs/promises';
import path from 'node:path';
import { homedir, tmpdir } from 'node:os';
import {
  loadConfiguration,
  serverConfigurationSchema,
  type ServerConfiguration,
} from './core/configuration.js';
import { canonicalJson } from './core/canonical.js';
import { CoreEngine } from './core/engine.js';
import { ServiceError } from './core/result.js';
import { WorkspaceResolver, canonicalPath, isWithin } from './core/workspace.js';
import { CONFIG_VERSION } from './version.js';
import { sweepTemporaryDirectories } from './core/temporary-directories.js';
import {
  PROFILES_ENV,
  parseProfilesEnv,
  type ProfileSelection,
} from './mcp/server/tool-profiles.js';
import { defaultDocsRoot } from './reference/docs-pack.js';

export function defaultConfigurationPath(): string {
  const configRoot =
    process.env.APPDATA ?? process.env.XDG_CONFIG_HOME ?? path.join(homedir(), '.config');
  return path.join(configRoot, 'hoi4-agent-tools', 'config.json');
}

export function configurationPath(arguments_: readonly string[] = process.argv.slice(2)): string {
  const index = arguments_.indexOf('--config');
  if (index >= 0) {
    const value = arguments_[index + 1];
    if (value === undefined || value.startsWith('--')) {
      throw new ServiceError('CONFIG_ARGUMENT_MISSING', '--config requires a file path');
    }
    return path.resolve(value);
  }
  if (process.env.HOI4_AGENT_CONFIG !== undefined)
    return path.resolve(process.env.HOI4_AGENT_CONFIG);
  return defaultConfigurationPath();
}

async function isDirectory(candidate: string): Promise<boolean> {
  try {
    return (await stat(candidate)).isDirectory();
  } catch {
    return false;
  }
}

async function isFile(candidate: string): Promise<boolean> {
  try {
    return (await stat(candidate)).isFile();
  } catch {
    return false;
  }
}

/**
 * Standard content directories that can be the only content in a valid local
 * mod. Keep this list limited to HOI4 roots so an arbitrary project directory
 * is not mistaken for a mod just because it contains a generic `common`
 * folder.
 */
const MOD_CONTENT_DIRECTORIES = [
  'events',
  'gfx',
  'history',
  'interface',
  'localisation',
  'localisation_synced',
  'map',
  'music',
  'portraits',
  'sound',
] as const;

const MOD_CONTENT_EXTENSIONS: Readonly<
  Record<(typeof MOD_CONTENT_DIRECTORIES)[number], readonly string[]>
> = {
  events: ['.txt'],
  gfx: ['.dds', '.gfx', '.png', '.tga'],
  history: ['.txt'],
  interface: ['.gfx', '.gui', '.txt'],
  localisation: ['.yml', '.yaml'],
  localisation_synced: ['.yml', '.yaml'],
  map: ['.bmp', '.csv', '.map', '.txt'],
  music: ['.asset', '.ogg', '.txt', '.wav'],
  portraits: ['.dds', '.jpg', '.jpeg', '.png', '.tga'],
  sound: ['.asset', '.ogg', '.txt', '.wav'],
};

const MOD_COMMON_DIRECTORIES = [
  'abilities',
  'ai_focuses',
  'ai_strategy',
  'ai_strategy_plans',
  'bop',
  'buildings',
  'characters',
  'continuous_focus',
  'decisions',
  'doctrines',
  'ideas',
  'mtth',
  'national_focus',
  'on_actions',
  'operations',
  'raids',
  'resistance_compliance_modifiers',
  'script_constants',
  'scripted_effects',
  'scripted_guis',
  'scripted_triggers',
  'special_projects',
  'technology_sharing',
  'technologies',
  'technology_tags',
  'units',
  'unit_tags',
] as const;

async function hasEntries(candidate: string, extensions?: readonly string[]): Promise<boolean> {
  try {
    const entries = await readdir(candidate, { withFileTypes: true });
    return entries.some(
      (entry) =>
        entry.isFile() &&
        (extensions === undefined ||
          extensions.some((extension) => entry.name.toLowerCase().endsWith(extension))),
    );
  } catch {
    return false;
  }
}

async function isRealDirectory(candidate: string): Promise<boolean> {
  try {
    const metadata = await lstat(candidate);
    return metadata.isDirectory() && !metadata.isSymbolicLink();
  } catch {
    return false;
  }
}

async function isLikelyGameRoot(candidate: string): Promise<boolean> {
  // Vanilla installations have an executable or launcher marker that a mod
  // root should never contain. The marker check also protects a nested cwd
  // such as `<game>/common` when the server is started from there.
  return (
    (await isFile(path.join(candidate, 'hoi4.exe'))) ||
    (await isFile(path.join(candidate, 'run_hoi4'))) ||
    (await isFile(path.join(candidate, 'steam_appid.txt')))
  );
}

async function isLikelyModRoot(candidate: string): Promise<boolean> {
  if (await isFile(path.join(candidate, 'descriptor.mod'))) return true;
  if (await isLikelyGameRoot(candidate)) return false;
  for (const directory of MOD_COMMON_DIRECTORIES) {
    if (await isRealDirectory(path.join(candidate, 'common', directory))) return true;
  }
  if (await isFile(path.join(candidate, 'common', 'combat_tactics.txt'))) return true;
  for (const directory of MOD_CONTENT_DIRECTORIES) {
    if (
      (await isRealDirectory(path.join(candidate, directory))) &&
      (await hasEntries(path.join(candidate, directory), MOD_CONTENT_EXTENSIONS[directory]))
    )
      return true;
  }
  return false;
}

async function findCurrentModRoot(start = process.cwd()): Promise<string> {
  for (let cursor = path.resolve(start); ;) {
    if (await isLikelyGameRoot(cursor)) break;
    if (await isLikelyModRoot(cursor)) return cursor;
    const parent = path.dirname(cursor);
    if (parent === cursor) break;
    cursor = parent;
  }
  throw new ServiceError(
    'AUTO_MOD_ROOT_NOT_FOUND',
    'Start the MCP from inside a Hearts of Iron IV mod or configure a server workspace',
    { currentDirectory: path.resolve(start) },
  );
}

async function firstExistingDirectory(candidates: readonly string[]): Promise<string | undefined> {
  for (const candidate of candidates) {
    if (await isDirectory(candidate)) return path.resolve(candidate);
  }
  return undefined;
}

function automaticGameRootCandidates(): string[] {
  const home = homedir();
  return [
    ...(process.env.HOI4_GAME_ROOT === undefined ? [] : [process.env.HOI4_GAME_ROOT]),
    path.join(
      process.env['ProgramFiles(x86)'] ?? 'C:\\Program Files (x86)',
      'Steam',
      'steamapps',
      'common',
      'Hearts of Iron IV',
    ),
    path.join(home, '.local', 'share', 'Steam', 'steamapps', 'common', 'Hearts of Iron IV'),
    path.join(home, '.steam', 'steam', 'steamapps', 'common', 'Hearts of Iron IV'),
    path.join(
      home,
      'Library',
      'Application Support',
      'Steam',
      'steamapps',
      'common',
      'Hearts of Iron IV',
    ),
  ];
}

function automaticStorageRoots(): { serverStateRoot: string; workspaceStorageRoot: string } {
  const home = homedir();
  const dataRoot =
    process.env.XDG_DATA_HOME ?? process.env.LOCALAPPDATA ?? path.join(home, '.local', 'share');
  const stateRoot =
    process.env.XDG_STATE_HOME ?? process.env.LOCALAPPDATA ?? path.join(home, '.local', 'state');
  return {
    serverStateRoot: path.join(stateRoot, 'hoi4-agent-tools', 'state'),
    workspaceStorageRoot: path.join(dataRoot, 'hoi4-agent-tools', 'workspaces'),
  };
}

function automaticWorkspaceId(modRoot: string): string {
  const slug = path
    .basename(modRoot)
    .normalize('NFKD')
    .toLowerCase()
    .replace(/[^a-z0-9]+/gu, '_')
    .replace(/^_+|_+$/gu, '')
    .slice(0, 48);
  return `auto_${slug.length === 0 ? 'mod' : slug}`;
}

/**
 * Build an in-memory configuration when a local agent starts inside a mod. With
 * `allowNoMod`, a start folder outside every mod gives a configuration with no workspace
 * instead of an error, so documentation search still works there.
 */
export async function automaticConfiguration(
  start = process.cwd(),
  options: { allowNoMod?: boolean } = {},
): Promise<ServerConfiguration> {
  let modRoot: string | undefined;
  try {
    modRoot = await findCurrentModRoot(start);
  } catch (error) {
    if (
      options.allowNoMod !== true ||
      !(error instanceof ServiceError) ||
      error.code !== 'AUTO_MOD_ROOT_NOT_FOUND'
    )
      throw error;
  }
  const gameRoot = await firstExistingDirectory(automaticGameRootCandidates());
  const storage = automaticStorageRoots();
  return serverConfigurationSchema.parse({
    version: CONFIG_VERSION,
    serverStateRoot: storage.serverStateRoot,
    workspaceStorageRoot: storage.workspaceStorageRoot,
    ...(gameRoot === undefined ? {} : { gameRoot }),
    workspaces:
      modRoot === undefined
        ? []
        : [
            {
              id: automaticWorkspaceId(modRoot),
              name: path.basename(modRoot),
              root: modRoot,
            },
          ],
  });
}

/**
 * Serve the working folder as one extra mod workspace when it is itself a mod (it has a
 * `descriptor.mod` and passes the mod detection) and no workspace already serves it
 * (maintainer decision D-176). Configured workspaces and their storage stay exactly as they are,
 * the configuration on disk is never written, and a working folder that is not a mod changes
 * nothing. Only the extra workspace gets storage of its own, outside the mod.
 *
 * Skipped, because the server's own checks would refuse the overlap and fail to start: a folder
 * that contains a configured workspace or mod root (a mod root that is itself the mod included).
 * A folder inside a configured workspace, or inside a direct child of a mod root, is already
 * served by that workspace.
 */
export async function withWorkingFolderMod(
  configuration: ServerConfiguration,
  start = process.cwd(),
): Promise<ServerConfiguration> {
  const folder = path.resolve(start);
  if (
    !(await isFile(path.join(folder, 'descriptor.mod'))) ||
    (await isLikelyGameRoot(folder)) ||
    !(await isLikelyModRoot(folder))
  )
    return configuration;
  const canonicalOrLexical = async (value: string): Promise<string> =>
    canonicalPath(value).catch(() => path.resolve(value));
  try {
    const canonical = await canonicalPath(folder);
    for (const workspace of configuration.workspaces) {
      const root = await canonicalOrLexical(workspace.root);
      if (isWithin(canonical, root) && !isWithin(root, canonical))
        reportWorkingFolderNote(
          'working_folder_mod_skipped',
          'The working folder is a mod that contains a configured workspace, so it is not served as an extra workspace.',
        );
      if (isWithin(root, canonical) || isWithin(canonical, root)) return configuration;
    }
    for (const modRoot of configuration.modRoots) {
      const root = await canonicalOrLexical(modRoot);
      if (isWithin(canonical, root)) {
        reportWorkingFolderNote(
          'working_folder_mod_skipped',
          'The working folder is a mod that is, or contains, a configured mod root, so it is not served as an extra workspace. Point modRoots at its parent folder, or pass workspaceId.',
        );
        return configuration;
      }
      if (!isWithin(root, canonical)) continue;
      // Discovery serves every real, non-hidden folder directly below a mod root.
      const child = path.relative(root, canonical).split(path.sep)[0] ?? '';
      const status = await lstat(path.join(root, child)).catch(() => undefined);
      if (!child.startsWith('.') && status?.isDirectory() === true && !status.isSymbolicLink())
        return configuration;
    }
    const storage = automaticStorageRoots();
    const baseId = automaticWorkspaceId(canonical);
    const taken = new Set(configuration.workspaces.map((workspace) => workspace.id));
    let id = baseId;
    for (let suffix = 2; taken.has(id); suffix += 1) id = `${baseId}_${suffix}`;
    const ownStorage =
      configuration.workspaceStorageRoot === undefined
        ? {
            artifactRoot: path.join(storage.workspaceStorageRoot, id, 'artifacts'),
            cacheRoot: path.join(storage.workspaceStorageRoot, id, 'cache'),
          }
        : {};
    return serverConfigurationSchema.parse({
      ...configuration,
      // Only a configuration with neither workspaces nor mod roots lacks a state root, so no
      // existing mod (configured or discovered) has its storage moved by this.
      ...(configuration.serverStateRoot === undefined &&
      configuration.workspaces.length === 0 &&
      configuration.modRoots.length === 0
        ? { serverStateRoot: storage.serverStateRoot }
        : {}),
      workspaces: [
        ...configuration.workspaces,
        { id, name: path.basename(canonical), root: canonical, ...ownStorage },
      ],
    });
  } catch {
    // The registration limit, a configuration that needs a state root, or an unreadable folder:
    // serve what is configured, and say so.
    reportWorkingFolderNote(
      'working_folder_mod_not_added',
      'The working folder is a mod but could not be added as an extra workspace (registration limit reached, no server state root, or unreadable folder); only the configured workspaces are served.',
    );
    return configuration;
  }
}

/** A note on stderr (never stdout) about the working-folder mod, without host paths. */
function reportWorkingFolderNote(event: string, message: string): void {
  process.stderr.write(`${canonicalJson({ level: 'warn', event, message })}\n`);
}

async function configurationExists(configPath: string): Promise<boolean> {
  try {
    return (await stat(configPath)).isFile();
  } catch {
    return false;
  }
}

export interface CreateEngineOptions {
  /**
   * `wait` (default) returns once interrupted rewrites in every workspace are recovered.
   * `background` returns before that: recovery reads every retained journal, which takes seconds
   * once a workspace holds large map writes, and a stdio client gives up on a slow handshake.
   * The caller must hold workspace requests until `engine.recovered()` settles.
   */
  recovery?: 'wait' | 'background';
  /**
   * `wait` (default) returns once every workspace is loaded, and throws the configuration or
   * workspace error that stops the server. `background` returns as soon as the configuration is
   * read, and loads nothing else: discovering the mods under a mod root takes seconds to tens of
   * seconds on a busy machine, and a stdio client gives up on a slow handshake, while a server
   * that is never called should hold no workspace. The workspaces load when the caller first
   * asks `engine.recovered()`, which it does for the first request that needs a workspace and
   * holds that request until it settles. Each workspace recovers on its first use
   * (`engine.recoverOnDemand`). A configuration or workspace error does not throw: it is
   * written to stderr as a `startup_failed` event, and every workspace lookup on the engine's
   * resolver fails with it, so the first call that needs a workspace reports its code.
   */
  workspaces?: 'wait' | 'background';
  /**
   * The tool profiles to list when neither the client (`HOI4_AGENT_TOOLS_PROFILES`) nor the
   * configuration chooses. The stdio entry passes `core`; without it every tool is listed, as the
   * HTTP server does.
   */
  defaultProfiles?: readonly ProfileSelection[];
  /**
   * Serve the working folder as an extra workspace when it is a mod outside the configured
   * roots ({@link withWorkingFolderMod}). The stdio entry sets it; the HTTP server does not.
   */
  workingFolderMod?: boolean;
}

async function loadStartupConfiguration(configPath: string): Promise<ServerConfiguration> {
  try {
    return await loadConfiguration(configPath);
  } catch (error) {
    const useAutomaticConfiguration =
      configPath === defaultConfigurationPath() &&
      process.env.HOI4_AGENT_CONFIG === undefined &&
      error instanceof ServiceError &&
      error.code === 'CONFIG_READ_FAILED' &&
      !(await configurationExists(configPath));
    if (!useAutomaticConfiguration) throw error;
    // Outside a mod there is no workspace, and the documentation tools still answer.
    return automaticConfiguration(process.cwd(), { allowNoMod: true });
  }
}

/** A startup failure on stderr, where the operator's log shows why the server cannot serve. */
function reportStartupFailure(error: unknown): void {
  process.stderr.write(
    `${canonicalJson({
      level: 'error',
      event: 'startup_failed',
      code:
        typeof error === 'object' && error !== null && 'code' in error
          ? String(error.code)
          : 'INTERNAL_ERROR',
      message: error instanceof Error ? error.message : String(error),
    })}
`,
  );
}

async function sweepTemporaryDirectoriesOf(resolver: WorkspaceResolver): Promise<void> {
  await sweepTemporaryDirectories(tmpdir(), {
    protectedRoots: [
      ...resolver
        .list()
        .flatMap((workspace) => [
          ...workspace.roots.map((root) => root.path),
          workspace.artifactRoot,
          workspace.cacheRoot,
        ]),
      ...(resolver.serverState() === undefined ? [] : [resolver.serverState()!.root]),
    ],
  }).catch(() => undefined);
}

export async function createEngine(
  configPath = configurationPath(),
  options: CreateEngineOptions = {},
): Promise<CoreEngine> {
  const background = options.workspaces === 'background';
  // The error that stops the server, which a background start reports instead of throwing.
  let startupError: unknown;
  let configuration: ServerConfiguration;
  try {
    configuration = await loadStartupConfiguration(configPath);
  } catch (error) {
    if (!background) throw error;
    startupError = error;
    // The tool list still comes from the profiles, and the documentation tools still answer.
    configuration = serverConfigurationSchema.parse({ version: CONFIG_VERSION });
  }
  // The stdio server lists the core tools unless the client or the file asks for more.
  const profiles =
    parseProfilesEnv(process.env[PROFILES_ENV]) ??
    configuration.profiles ??
    options.defaultProfiles;
  if (profiles !== undefined) configuration = { ...configuration, profiles: [...profiles] };
  // The command-line servers read a fetched docs pack from the user's data folder by default.
  if (configuration.docsRoot === undefined)
    configuration = { ...configuration, docsRoot: defaultDocsRoot() };
  if (options.workingFolderMod === true && startupError === undefined)
    configuration = await withWorkingFolderMod(configuration);
  if (!background) {
    const resolver = await WorkspaceResolver.create(configuration);
    await sweepTemporaryDirectoriesOf(resolver);
    const engine = new CoreEngine(resolver);
    // A failed background recovery is the caller's to report through `engine.recovered()`.
    if (options.recovery === 'background') engine.initialize().catch(() => undefined);
    else await engine.initialize();
    return engine;
  }
  let resolver: WorkspaceResolver;
  try {
    resolver = await WorkspaceResolver.prepare(configuration);
  } catch (error) {
    startupError ??= error;
    resolver = await WorkspaceResolver.prepare({
      ...serverConfigurationSchema.parse({ version: CONFIG_VERSION }),
      ...(configuration.profiles === undefined ? {} : { profiles: configuration.profiles }),
      ...(configuration.docsRoot === undefined ? {} : { docsRoot: configuration.docsRoot }),
    });
  }
  const engine = new CoreEngine(resolver);
  if (startupError !== undefined) {
    resolver.failStartup(startupError);
    reportStartupFailure(startupError);
    return engine;
  }
  // Neither the loading nor the recovery of a workspace starts until a request needs one: the
  // transport asks `engine.recovered()` for the first such request, and each workspace
  // recovers on its first use.
  engine.recoverOnDemand();
  engine.deferStartup(async () => {
    try {
      await resolver.populate();
    } catch (error) {
      reportStartupFailure(error);
      return;
    }
    await sweepTemporaryDirectoriesOf(resolver);
  });
  return engine;
}
