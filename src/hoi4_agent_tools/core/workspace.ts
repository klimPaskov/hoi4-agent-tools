import { realpathSync } from 'node:fs';
import { lstat, mkdir, opendir, readFile, readdir, realpath } from 'node:fs/promises';
import path from 'node:path';
import {
  WORKSPACE_MAX_REGISTRATIONS,
  workspaceRegistrationSchema,
  type ServerConfiguration,
  type WorkspaceRegistration,
} from './configuration.js';
import { compareCodeUnits, hashCanonical, sha256Bytes } from './canonical.js';
import { z } from 'zod/v4';
import { sharedResidentEngine } from './resident-engine.js';
import { ServiceError } from './result.js';
import { ServerState } from './server-state.js';
import { parseClausewitz } from './source/parser.js';

export type RootAccess = 'read' | 'write';
export type RootKind = 'mod' | 'game' | 'dlc' | 'dependency' | 'artifact' | 'cache' | 'fixture';

/** Omitted MCP workspace arguments resolve to the mod containing the server cwd. */
export const CURRENT_WORKSPACE_ID = 'current';

export interface ResolvedRoot {
  kind: RootKind;
  path: string;
  writable: boolean;
  loadOrder: number;
  replacePaths: string[];
  /**
   * The replace paths the workspace identity was derived from at startup. A descriptor changed
   * while the server runs updates `replacePaths` for later scans, but jobs, transactions and
   * caches stay scoped to the identity they started under.
   */
  identityReplacePaths?: string[];
  /** Display label for a DLC layer: its installed folder name. */
  label?: string;
}

/** An installed DLC data folder layered between the base game and mods. */
export interface DlcLayer {
  id: number;
  folder: string;
  path: string;
}

export interface ResolvedWorkspace {
  id: string;
  name: string;
  registration: WorkspaceRegistration;
  roots: ResolvedRoot[];
  modRoot: string;
  gameRoot?: string;
  dependencyRoots: string[];
  dlcLayers: DlcLayer[];
  artifactRoot: string;
  cacheRoot: string;
  fixtureRoot?: string;
  wikiRoot?: string;
  scriptDocsRoot?: string;
  writeEnabled: boolean;
  /** SHA-256 binding for the canonical root topology and source-resolution behavior. */
  workspaceIdentity: string;
  /** Configured-workspace identity used to isolate generated artifacts. */
  ownerIdentity: string;
}

const DLC_CONTAINERS = ['dlc', 'integrated_dlc'] as const;
const MAX_DLC_LAYERS = 256;
const MAX_DESCRIPTOR_BYTES = 64 * 1024;

/**
 * Installed DLC data folders in the order the engine loads them: after the base game and
 * before mods, sorted by the internal ID in each folder's `dlcNNN.dlc` descriptor. Only real
 * directories inside the game root are admitted; archives are not unpacked.
 */
async function discoverDlcLayers(gameRoot: string): Promise<DlcLayer[]> {
  const layers: DlcLayer[] = [];
  for (const container of DLC_CONTAINERS) {
    let entries;
    try {
      entries = await readdir(path.join(gameRoot, container), { withFileTypes: true });
    } catch (error) {
      if (['ENOENT', 'ENOTDIR'].includes((error as NodeJS.ErrnoException).code ?? '')) continue;
      throw error;
    }
    for (const entry of entries) {
      if (!entry.isDirectory() || !/^[A-Za-z0-9_.-]{1,128}$/u.test(entry.name)) continue;
      const folder = path.join(gameRoot, container, entry.name);
      let names: string[];
      try {
        names = await readdir(folder);
      } catch {
        continue;
      }
      const descriptor = names
        .map((name) => /^dlc(\d{1,6})\.dlc$/iu.exec(name))
        .find((match): match is RegExpExecArray => match !== null);
      if (descriptor === undefined) continue;
      const canonical = await canonicalPath(folder);
      if (!isWithin(gameRoot, canonical) || canonical === gameRoot) continue;
      layers.push({ id: Number(descriptor[1]), folder: entry.name, path: canonical });
    }
  }
  if (layers.length > MAX_DLC_LAYERS)
    throw new ServiceError(
      'WORKSPACE_DLC_LIMIT',
      `The game root lists more than ${MAX_DLC_LAYERS} DLC folders`,
    );
  return layers.sort(
    (left, right) => left.id - right.id || compareCodeUnits(left.folder, right.folder),
  );
}

/**
 * `supported_version` for a new descriptor.mod when the installed game's version cannot be read.
 * The game rejects `1.*` as an invalid supported_version.
 */
export const FALLBACK_SUPPORTED_VERSION = '1.20.*';

/** `<major>.<minor>.*` of `rawVersion` in the installed game's `launcher-settings.json`. */
export async function gameSupportedVersion(
  gameRoot: string | undefined,
): Promise<string | undefined> {
  if (gameRoot === undefined) return undefined;
  try {
    const settings = path.join(gameRoot, 'launcher-settings.json');
    const metadata = await lstat(settings);
    if (!metadata.isFile() || metadata.size > MAX_DESCRIPTOR_BYTES) return undefined;
    const parsed = JSON.parse(
      (await readFile(settings, 'utf8')).replace(/^\uFEFF/u, ''),
    ) as unknown;
    const raw = (parsed as { rawVersion?: unknown } | null)?.rawVersion;
    if (typeof raw !== 'string') return undefined;
    const match = /^(\d{1,4})\.(\d{1,4})(?:\.|$)/u.exec(raw);
    return match === null ? undefined : `${match[1]}.${match[2]}.*`;
  } catch {
    return undefined;
  }
}

export interface ModDescriptor {
  name?: string;
  version?: string;
  supportedVersion?: string;
  remoteFileId?: string;
  tags: string[];
  dependencies: string[];
  replacePaths: string[];
}

/** Read a mod's `descriptor.mod` metadata, or `undefined` when it is absent or unreadable. */
export async function readModDescriptor(root: string): Promise<ModDescriptor | undefined> {
  const descriptor = path.join(root, 'descriptor.mod');
  let bytes: Buffer;
  try {
    const metadata = await lstat(descriptor);
    if (!metadata.isFile() || metadata.size > MAX_DESCRIPTOR_BYTES) return undefined;
    bytes = await readFile(descriptor);
  } catch {
    return undefined;
  }
  const document = parseClausewitz(bytes, descriptor);
  const result: ModDescriptor = { tags: [], dependencies: [], replacePaths: [] };
  const text = (value: string) => value.slice(0, 256);
  for (const entry of document.root.entries) {
    if (entry.type !== 'assignment') continue;
    const key = entry.key.value.toLowerCase();
    if (entry.value.type === 'scalar') {
      const value = text(entry.value.value);
      if (key === 'name') result.name = value;
      else if (key === 'version') result.version = value;
      else if (key === 'supported_version') result.supportedVersion = value;
      else if (key === 'remote_file_id') result.remoteFileId = value;
      else if (key === 'replace_path' && result.replacePaths.length < 64)
        result.replacePaths.push(value);
      continue;
    }
    const list =
      key === 'tags' ? result.tags : key === 'dependencies' ? result.dependencies : undefined;
    if (list === undefined) continue;
    for (const item of entry.value.entries)
      if (item.type === 'scalar' && list.length < 64) list.push(text(item.value));
  }
  return result;
}

/**
 * `replace_path` entries from a mod descriptor. The engine unloads earlier-loaded files
 * under each path. Entries that are not safe relative folders are ignored.
 */
export async function descriptorReplacePaths(root: string): Promise<string[]> {
  const descriptor = path.join(root, 'descriptor.mod');
  let bytes: Buffer;
  try {
    const metadata = await lstat(descriptor);
    if (!metadata.isFile() || metadata.size > MAX_DESCRIPTOR_BYTES) return [];
    bytes = await readFile(descriptor);
  } catch {
    return [];
  }
  const document = parseClausewitz(bytes, descriptor);
  const paths: string[] = [];
  for (const entry of document.root.entries) {
    if (
      entry.type !== 'assignment' ||
      entry.key.value.toLowerCase() !== 'replace_path' ||
      entry.value.type !== 'scalar'
    )
      continue;
    const normalized = entry.value.value.replaceAll('\\', '/').replace(/\/+$/u, '');
    if (
      normalized.length === 0 ||
      normalized.length > 1024 ||
      normalized.startsWith('/') ||
      normalized.includes(':') ||
      /[*?[\]{}!\0]/u.test(normalized) ||
      normalized.split('/').some((segment) => segment === '..' || segment === '.' || segment === '')
    )
      continue;
    if (!paths.includes(normalized)) paths.push(normalized);
  }
  return paths;
}

async function exists(value: string, signal?: AbortSignal): Promise<boolean> {
  signal?.throwIfAborted();
  try {
    await lstat(value);
    signal?.throwIfAborted();
    return true;
  } catch (error) {
    if ((error as Error).name === 'AbortError') throw error;
    return false;
  }
}

/** How often {@link canonicalPath} walks again after a path vanished during the walk. */
const CANONICAL_PATH_ATTEMPTS = 4;

/**
 * The real path of `input`, or of its nearest existing ancestor followed by the missing segments.
 * A path can vanish between the existence check and `realpath` (another rewrite releasing the
 * workspace lock directory); the walk then starts again and resolves it through its ancestor. A
 * path that keeps failing (a dangling link) still throws `ENOENT`.
 */
export async function canonicalPath(input: string, signal?: AbortSignal): Promise<string> {
  for (let attempt = 1; ; attempt++) {
    try {
      return await canonicalPathOnce(input, signal);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT' || attempt >= CANONICAL_PATH_ATTEMPTS)
        throw error;
    }
  }
}

async function canonicalPathOnce(input: string, signal?: AbortSignal): Promise<string> {
  signal?.throwIfAborted();
  const absolute = path.resolve(input);
  if (await exists(absolute, signal)) {
    const canonical = path.normalize(await realpath(absolute));
    signal?.throwIfAborted();
    return canonical;
  }

  const suffix: string[] = [];
  let cursor = absolute;
  while (!(await exists(cursor, signal))) {
    signal?.throwIfAborted();
    const parent = path.dirname(cursor);
    if (parent === cursor) {
      throw new ServiceError(
        'PATH_NO_EXISTING_ANCESTOR',
        `Path has no existing ancestor: ${input}`,
      );
    }
    suffix.unshift(path.basename(cursor));
    cursor = parent;
  }
  const canonical = path.normalize(path.join(await realpath(cursor), ...suffix));
  signal?.throwIfAborted();
  return canonical;
}

export function isWithin(root: string, candidate: string): boolean {
  const relative = path.relative(root, candidate);
  return (
    relative === '' ||
    (!relative.startsWith(`..${path.sep}`) && relative !== '..' && !path.isAbsolute(relative))
  );
}

function pathsOverlap(left: string, right: string): boolean {
  return isWithin(left, right) || isWithin(right, left);
}

function discoveredWorkspaceId(rootPath: string): string {
  const basename = path.basename(rootPath);
  const slug = basename
    .normalize('NFKD')
    .toLowerCase()
    .replace(/[^a-z0-9]+/gu, '_')
    .replace(/^_+|_+$/gu, '')
    .slice(0, 40);
  const identityPath = process.platform === 'win32' ? rootPath.toLowerCase() : rootPath;
  return `mod_${slug.length === 0 ? 'workspace' : slug}_${sha256Bytes(identityPath).slice(0, 12)}`;
}

function workspaceAliasSlug(value: string): string {
  return value
    .normalize('NFKD')
    .toLowerCase()
    .replace(/[^a-z0-9]+/gu, '_')
    .replace(/^_+|_+$/gu, '')
    .slice(0, 48);
}

function workspaceAliases(workspace: ResolvedWorkspace): Set<string> {
  const slug = workspaceAliasSlug(path.basename(workspace.modRoot));
  const nameSlug = workspaceAliasSlug(workspace.name);
  return new Set([
    slug,
    nameSlug,
    `auto_${slug}`,
    `auto_${nameSlug}`,
    `mod_${slug}`,
    `mod_${nameSlug}`,
  ]);
}

const WORKSPACE_CONTEXT_FIX =
  'Pass workspaceId with a mod folder name from modFolders, start the client in the mod folder, or set defaultWorkspace in the server configuration';
const WORKSPACE_CANDIDATE_LIMIT = 32;

/**
 * The mods a caller could name, bounded and without host paths: their folder names, which
 * `workspaceId` accepts, and one line that says what to pass.
 */
function workspaceCandidates(workspaces: readonly ResolvedWorkspace[]): {
  modFolders: string[];
  workspaceCount: number;
  fix: string;
} {
  const modFolders = workspaces
    .slice(0, WORKSPACE_CANDIDATE_LIMIT)
    .map(({ modRoot }) => path.basename(modRoot));
  const example = modFolders[0];
  return {
    modFolders,
    workspaceCount: workspaces.length,
    fix:
      example === undefined
        ? 'Add a mod folder to modRoots in the server configuration'
        : `Pass "workspaceId":${JSON.stringify(example)} (or another folder in modFolders)`,
  };
}

function requestedWorkspaceAlias(value: string): string {
  const staleDiscovered = /^mod_(.+)_[a-f0-9]{12}$/u.exec(value);
  return staleDiscovered?.[1] ?? value;
}

/**
 * Hash the resolved root topology without persisting canonical host paths. Canonicalization happens
 * before this function is called, so filesystem aliases converge on the same stable identity.
 */
export function resolvedWorkspaceIdentity(
  workspace: Pick<ResolvedWorkspace, 'id' | 'registration' | 'roots'>,
): string {
  return hashCanonical({
    id: workspace.id,
    roots: workspace.roots.map(
      ({ kind, path: rootPath, loadOrder, writable, replacePaths, identityReplacePaths }) => ({
        kind,
        rootHash: sha256Bytes(process.platform === 'win32' ? rootPath.toLowerCase() : rootPath),
        loadOrder,
        writable,
        replacePaths: identityReplacePaths ?? replacePaths,
      }),
    ),
    behavior: {
      kind: workspace.registration.kind,
      relativeRoots: workspace.registration.roots,
      replacePaths: [...workspace.registration.replacePaths].sort((left, right) =>
        compareCodeUnits(left, right),
      ),
    },
  });
}

function configuredOwnerIdentity(workspaceIdentity: string): string {
  return hashCanonical({
    domain: 'hoi4-agent-configured-workspace-owner-v1',
    workspaceIdentity,
  });
}

function containsAsciiControlCharacter(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    if (value.charCodeAt(index) <= 0x1f) return true;
  }
  return false;
}

export function isPortablePathSegment(segment: string): boolean {
  const windowsDevice =
    /^(?:con|prn|aux|nul|clock\$|conin\$|conout\$|com(?:[1-9]|[¹²³])|lpt(?:[1-9]|[¹²³]))(?:\.|$)/iu;
  return (
    segment.length > 0 &&
    !containsAsciiControlCharacter(segment) &&
    !/[<>:"|?*]/u.test(segment) &&
    !windowsDevice.test(segment) &&
    !/[. ]$/u.test(segment)
  );
}

/** Resolve a generated-storage descendant without permitting an existing link to escape its root. */
export async function containedGeneratedPath(root: string, ...segments: string[]): Promise<string> {
  const candidate = await canonicalPath(path.join(root, ...segments));
  if (!isWithin(root, candidate)) {
    throw new ServiceError(
      'PATH_GENERATED_ROOT_ESCAPE',
      'Generated storage path escapes its configured root',
    );
  }
  return candidate;
}

/** The refusals that name the offending relative path in their details. */
const PATH_REFUSALS_WITH_PATH = new Set([
  'PATH_TRAVERSAL',
  'PATH_ALTERNATE_STREAM',
  'PATH_WINDOWS_DEVICE',
]);

const enginePathAnswerSchema = z.union([
  z
    .object({
      resolved: z
        .object({ path: z.string().min(1), root: z.number().int().nonnegative() })
        .strict()
        .nullable(),
    })
    .strict(),
  z
    .object({ refusal: z.object({ code: z.string().min(1), message: z.string() }).strict() })
    .strict(),
]);

type EnginePathAnswer =
  { path: string; root: number } | { refusal: { code: string; message: string } } | undefined;

/**
 * Resolve a workspace-relative path in `roots` with the engine's `paths.resolve` (ADR 0089): its
 * refusal, its real path and the index of the root it resolved in, or `undefined` when no root
 * holds it. A missing engine is `ENGINE_UNAVAILABLE`; a file system failure is rethrown with its
 * error code, as the TypeScript walk threw it.
 */
async function engineResolvePath(request: {
  relativePath: string;
  access: RootAccess;
  roots: readonly Pick<ResolvedRoot, 'path' | 'kind' | 'loadOrder' | 'writable'>[];
  rootKinds?: RootKind[];
  reserved?: string[];
  inRoot?: boolean;
}): Promise<EnginePathAnswer> {
  const outcome = await sharedResidentEngine().request('paths.resolve', {
    relativePath: request.relativePath,
    access: request.access,
    roots: request.roots.map(({ path: rootPath, kind, loadOrder, writable }) => ({
      path: rootPath,
      kind,
      loadOrder,
      writable,
    })),
    ...(request.rootKinds === undefined ? {} : { rootKinds: request.rootKinds }),
    ...(request.reserved === undefined ? {} : { reserved: request.reserved }),
    ...(request.inRoot === true ? { inRoot: true } : {}),
  });
  if (!outcome.ok) {
    if (outcome.kind === 'error' && outcome.code === 'io_error')
      throw Object.assign(new Error(outcome.message), {
        code: typeof outcome.details.errno === 'string' ? outcome.details.errno : 'EIO',
      });
    throw new ServiceError(
      'ENGINE_UNAVAILABLE',
      outcome.message,
      outcome.kind === 'unavailable' ? { reason: outcome.reason } : { code: outcome.code },
    );
  }
  const parsed = enginePathAnswerSchema.safeParse(outcome.response.result);
  if (!parsed.success)
    throw new ServiceError('ENGINE_UNAVAILABLE', 'hoi4-engine paths.resolve answered out of shape');
  const answer = parsed.data;
  if ('refusal' in answer) return { refusal: answer.refusal };
  if (answer.resolved === null) return undefined;
  if (answer.resolved.root >= request.roots.length)
    throw new ServiceError('ENGINE_UNAVAILABLE', 'hoi4-engine paths.resolve named an unknown root');
  return answer.resolved;
}

function pathRefusal(
  refusal: { code: string; message: string },
  relativePath: string,
): ServiceError {
  return new ServiceError(
    refusal.code,
    refusal.message,
    PATH_REFUSALS_WITH_PATH.has(refusal.code) ? { relativePath } : undefined,
  );
}

/**
 * Refuse a relative path that could leave a root or is not portable, without resolving it. The
 * `.hoi4-agent` rule needs a workspace, so it is left to the resolution itself.
 */
async function refuseUnsafeRelativePath(relativePath: string): Promise<void> {
  const checked = await engineResolvePath({ relativePath, access: 'read', roots: [] });
  if (
    checked !== undefined &&
    'refusal' in checked &&
    checked.refusal.code !== 'PATH_GENERATED_STORAGE_RESERVED'
  )
    throw pathRefusal(checked.refusal, relativePath);
}

export class WorkspaceResolver {
  readonly #byId = new Map<string, ResolvedWorkspace>();
  /** Size and modification time of each descriptor when its `replace_path` entries were read. */
  readonly #descriptorStamps = new Map<string, string>();
  readonly #discoveredWorkspaceIds = new Set<string>();
  #storageRoots: string[] = [];
  #modRoots: string[] = [];
  #workspaceStorageRoot?: string;
  #serverStateRoot?: string;
  #serverState?: ServerState;
  #defaultWorkspaceId?: string;
  /** `prepared`: roots checked, no workspace loaded yet. `ready`: every workspace is loaded. */
  #state: 'prepared' | 'populating' | 'ready' = 'prepared';
  #population?: Promise<void>;
  #startupError?: Error;
  #useHook: ((workspaceId: string) => Promise<void>) | undefined;

  private constructor(private readonly configuration: ServerConfiguration) {}

  /** Check the configured roots and load every workspace. */
  static async create(configuration: ServerConfiguration): Promise<WorkspaceResolver> {
    const resolver = await WorkspaceResolver.prepare(configuration);
    await resolver.populate();
    return resolver;
  }

  /**
   * The quick half of {@link create}: check the configured roots and open the server state. The
   * resolver answers `config()` and `serverState()` at once, and no workspace is loaded until
   * {@link populate} runs. A stdio server uses this to answer its handshake while the slow
   * half, which reads every mod folder, is still running.
   */
  static async prepare(configuration: ServerConfiguration): Promise<WorkspaceResolver> {
    const resolver = new WorkspaceResolver(configuration);
    if (configuration.serverStateRoot !== undefined) {
      resolver.#serverStateRoot = await canonicalPath(configuration.serverStateRoot);
    }
    resolver.#storageRoots = await Promise.all(
      configuration.storageRoots.map((root) => canonicalPath(root)),
    );
    resolver.#modRoots = await Promise.all(
      configuration.modRoots.map(async (root) => {
        const status = await lstat(root).catch(() => undefined);
        if (status === undefined || !status.isDirectory() || status.isSymbolicLink()) {
          throw new ServiceError(
            'WORKSPACE_MOD_ROOT_UNSAFE',
            'Configured mod roots must be existing real directories',
          );
        }
        return canonicalPath(root);
      }),
    );
    for (const [index, candidate] of resolver.#modRoots.entries()) {
      if (resolver.#modRoots.slice(0, index).some((root) => pathsOverlap(root, candidate))) {
        throw new ServiceError(
          'WORKSPACE_MOD_ROOT_OVERLAP',
          'Configured mod roots must be distinct and non-overlapping',
        );
      }
    }
    if (configuration.workspaceStorageRoot !== undefined) {
      resolver.#workspaceStorageRoot = await canonicalPath(configuration.workspaceStorageRoot);
      if (resolver.#modRoots.some((root) => pathsOverlap(root, resolver.#workspaceStorageRoot!))) {
        throw new ServiceError(
          'WORKSPACE_STORAGE_ROOT_OVERLAP',
          'Workspace storage root must not overlap a configured mod root',
        );
      }
      resolver.#storageRoots.push(resolver.#workspaceStorageRoot);
    }
    if (resolver.#serverStateRoot !== undefined) {
      for (const root of [
        ...resolver.#storageRoots,
        ...resolver.#modRoots,
        ...(configuration.gameRoot === undefined
          ? []
          : [await canonicalPath(configuration.gameRoot)]),
      ]) {
        if (pathsOverlap(resolver.#serverStateRoot, root)) {
          throw new ServiceError(
            'SERVER_STATE_ROOT_OVERLAP',
            'Server state root must not overlap a registration or generated-storage capability root',
          );
        }
      }
    }
    if (configuration.serverStateRoot !== undefined) {
      // No key is written while a configured workspace overlaps the state root; the full
      // check of each workspace runs later, in `populate`.
      await resolver.#assertServerStateClearOfConfiguredWorkspaces();
      resolver.#serverState = await ServerState.create(configuration.serverStateRoot);
      resolver.#serverStateRoot = resolver.#serverState.root;
    }
    return resolver;
  }

  /** The cheap part of the registration checks: every configured root against the state root. */
  async #assertServerStateClearOfConfiguredWorkspaces(): Promise<void> {
    const stateRoot = this.#serverStateRoot;
    if (stateRoot === undefined) return;
    for (const configured of this.configuration.workspaces) {
      const registration = this.withGlobalWorkspaceDefaults(configured);
      const candidates = [
        registration.root,
        registration.gameRoot,
        registration.artifactRoot,
        registration.cacheRoot,
        registration.fixtureRoot,
        registration.wikiRoot,
        registration.scriptDocsRoot,
        ...registration.dependencyRoots,
        ...registration.dependencies.map(({ root }) => root),
      ].filter((candidate): candidate is string => candidate !== undefined);
      for (const candidate of candidates) {
        if (pathsOverlap(stateRoot, await canonicalPath(candidate))) {
          throw new ServiceError(
            'SERVER_STATE_ROOT_OVERLAP',
            'Server state root must not overlap a workspace source or generated-storage root',
            { workspaceId: registration.id },
          );
        }
      }
    }
  }

  /**
   * The slow half of {@link create}: resolve every configured workspace and discover the mods
   * under the mod roots. It runs once; later calls return the same promise, which rejects with
   * the same error.
   */
  populate(): Promise<void> {
    if (this.#startupError !== undefined) return Promise.reject(this.#startupError);
    this.#population ??= this.#populate().then(
      () => {
        this.#state = 'ready';
      },
      (error: unknown) => {
        throw this.failStartup(error);
      },
    );
    return this.#population;
  }

  /**
   * Make every workspace lookup fail with `error`, the reason the server could not start. A
   * stdio server keeps answering its handshake and reports this on the first call that needs
   * a workspace.
   */
  failStartup(error: unknown): Error {
    this.#startupError ??=
      error instanceof ServiceError
        ? error
        : new ServiceError(
            'INTERNAL_ERROR',
            error instanceof Error ? error.message : String(error),
          );
    return this.#startupError;
  }

  /**
   * Run `hook` with the workspace's ID before each file access through this resolver
   * (`refreshDescriptors`, `resolvePath`, `resolvePathInRoot`). The engine uses it to
   * recover a workspace on its first use.
   */
  onWorkspaceUse(hook: (workspaceId: string) => Promise<void>): void {
    this.#useHook = hook;
  }

  /** The reason the server could not start, when it could not. */
  startupError(): Error | undefined {
    return this.#startupError;
  }

  #assertUsable(): void {
    if (this.#startupError !== undefined) throw this.#startupError;
    if (this.#state !== 'ready')
      throw new ServiceError(
        'WORKSPACE_STARTUP_PENDING',
        'The workspaces are still loading; retry in a moment',
      );
  }

  async #populate(): Promise<void> {
    const configuration = this.configuration;
    this.#state = 'populating';
    for (const configured of configuration.workspaces) {
      if (configured.id === CURRENT_WORKSPACE_ID) {
        throw new ServiceError(
          'WORKSPACE_ID_RESERVED',
          `Workspace ID is reserved for the current working mod: ${CURRENT_WORKSPACE_ID}`,
        );
      }
      const registration = this.withGlobalWorkspaceDefaults(configured);
      const workspace = await this.resolveRegistration(registration);
      if (this.#byId.has(workspace.id)) {
        throw new ServiceError('WORKSPACE_DUPLICATE', `Duplicate workspace ID: ${workspace.id}`);
      }
      this.assertWorkspaceIsolation(workspace);
      this.#byId.set(workspace.id, workspace);
    }
    await this.discoverModWorkspaces();
    if (configuration.defaultWorkspace !== undefined) {
      const id = this.#resolveWorkspaceId(configuration.defaultWorkspace);
      if (this.#byId.get(id)?.registration.kind !== 'mod') {
        throw new ServiceError(
          'WORKSPACE_DEFAULT_UNKNOWN',
          `The configured default workspace is not a registered mod workspace: ${configuration.defaultWorkspace}`,
          { defaultWorkspace: configuration.defaultWorkspace },
        );
      }
      this.#defaultWorkspaceId = id;
    }
  }

  config(): ServerConfiguration {
    return this.configuration;
  }

  /** Resolve the implicit workspace used by local coding-agent calls. */
  resolveCurrentWorkspaceId(principal?: string): string {
    this.#assertUsable();
    return this.#resolveCurrentWorkspaceId(principal);
  }

  #resolveCurrentWorkspaceId(principal?: string): string {
    const workspaces = this.#list(principal).filter(
      ({ registration }) => registration.kind === 'mod',
    );
    if (workspaces.length === 0) {
      throw new ServiceError(
        'WORKSPACE_CONTEXT_NOT_FOUND',
        'No writable mod workspace is configured for the MCP server',
        workspaceCandidates(workspaces),
      );
    }

    const currentDirectory = path.normalize(process.cwd());
    // Workspace roots are canonical, so a symlink, junction or 8.3 name must be resolved too.
    let canonicalDirectory = currentDirectory;
    try {
      canonicalDirectory = path.normalize(realpathSync.native(currentDirectory));
    } catch {
      // A vanished working folder keeps its lexical form.
    }
    const containing = workspaces.filter(
      (workspace) =>
        isWithin(workspace.modRoot, currentDirectory) ||
        isWithin(workspace.modRoot, canonicalDirectory),
    );
    if (containing.length === 1) return containing[0]!.id;
    if (containing.length > 1) {
      throw new ServiceError(
        'WORKSPACE_CONTEXT_AMBIGUOUS',
        'The MCP working directory is inside more than one writable mod workspace',
        { currentDirectory },
      );
    }
    const fallback = this.fallbackWorkspaceId(workspaces);
    if (fallback !== undefined) return fallback;
    throw new ServiceError(
      'WORKSPACE_CONTEXT_REQUIRED',
      `The MCP working directory does not identify one writable mod workspace. ${WORKSPACE_CONTEXT_FIX}`,
      { currentDirectory, ...workspaceCandidates(workspaces) },
    );
  }

  /** Resolve the active mod from filesystem roots advertised by the connected MCP client. */
  async resolveClientWorkspaceId(
    rootPaths: readonly string[],
    principal?: string,
  ): Promise<string> {
    this.#assertUsable();
    const canonicalRoots = await Promise.all(rootPaths.map((rootPath) => canonicalPath(rootPath)));
    const workspaces = this.#list(principal).filter(
      ({ registration }) => registration.kind === 'mod',
    );
    const matches = workspaces.filter((workspace) =>
      canonicalRoots.some(
        (rootPath) =>
          isWithin(workspace.modRoot, rootPath) || isWithin(rootPath, workspace.modRoot),
      ),
    );
    if (matches.length === 1) return matches[0]!.id;
    if (matches.length === 0) {
      const fallback = this.fallbackWorkspaceId(workspaces);
      if (fallback !== undefined) return fallback;
      throw new ServiceError(
        'WORKSPACE_CONTEXT_NOT_FOUND',
        workspaces.length === 0
          ? 'No writable mod workspace is configured for the MCP server'
          : `The active MCP client roots do not identify a registered HOI4 mod workspace. ${WORKSPACE_CONTEXT_FIX}`,
        workspaceCandidates(workspaces),
      );
    }
    throw new ServiceError(
      'WORKSPACE_CONTEXT_AMBIGUOUS',
      'The active MCP client roots identify more than one HOI4 mod workspace',
      { workspaceIds: matches.map(({ id }) => id) },
    );
  }

  /**
   * The mod used when neither the client roots nor the working directory name one: the
   * configured default when the caller may use it, else the only mod the caller can see.
   */
  private fallbackWorkspaceId(workspaces: readonly ResolvedWorkspace[]): string | undefined {
    if (
      this.#defaultWorkspaceId !== undefined &&
      workspaces.some(({ id }) => id === this.#defaultWorkspaceId)
    ) {
      return this.#defaultWorkspaceId;
    }
    return workspaces.length === 1 ? workspaces[0]!.id : undefined;
  }

  /** Find one mod containing an existing source path when a stale client root selected another mod. */
  async resolveUniqueModSourceWorkspaceId(
    relativePath: string,
    principal?: string,
    signal?: AbortSignal,
  ): Promise<string | undefined> {
    const matches: string[] = [];
    for (const workspace of this.list(principal)) {
      signal?.throwIfAborted();
      if (workspace.registration.kind !== 'mod') continue;
      try {
        const resolved = await this.resolvePath(
          workspace.id,
          relativePath,
          'read',
          ['mod'],
          principal,
        );
        signal?.throwIfAborted();
        if ((await lstat(resolved.path)).isFile()) matches.push(workspace.id);
      } catch (error) {
        if ((error as Error).name === 'AbortError') throw error;
      }
    }
    if (matches.length === 0) return undefined;
    if (matches.length === 1) return matches[0];
    throw new ServiceError(
      'WORKSPACE_SOURCE_AMBIGUOUS',
      `The requested source exists in more than one mod workspace: ${relativePath}`,
      { relativePath, workspaceIds: matches },
    );
  }

  resolveWorkspaceId(workspaceId: string, principal?: string): string {
    this.#assertUsable();
    return this.#resolveWorkspaceId(workspaceId, principal);
  }

  #resolveWorkspaceId(workspaceId: string, principal?: string): string {
    if (workspaceId === CURRENT_WORKSPACE_ID) return this.#resolveCurrentWorkspaceId(principal);
    if (this.#byId.has(workspaceId)) return workspaceId;

    const alias = requestedWorkspaceAlias(workspaceId);
    // A folder name as the file manager shows it ("My Mod") names the same mod as its slug.
    const slug = workspaceAliasSlug(alias);
    const matches = this.#list(principal).filter((workspace) => {
      if (workspace.registration.kind !== 'mod') return false;
      const aliases = workspaceAliases(workspace);
      return aliases.has(alias) || (slug !== '' && aliases.has(slug));
    });
    if (matches.length === 1) return matches[0]!.id;
    if (matches.length > 1) {
      throw new ServiceError(
        'WORKSPACE_CONTEXT_AMBIGUOUS',
        `More than one mod workspace matches: ${workspaceId}`,
        { workspaceId, workspaceIds: matches.map(({ id }) => id) },
      );
    }
    return workspaceId;
  }

  serverState(): ServerState | undefined {
    return this.#serverState;
  }

  private withGlobalWorkspaceDefaults(registration: WorkspaceRegistration): WorkspaceRegistration {
    const gameRoot =
      registration.kind === 'mod' && registration.gameRoot === undefined
        ? this.configuration.gameRoot
        : registration.gameRoot;
    const storageBase =
      this.#workspaceStorageRoot === undefined
        ? undefined
        : path.join(this.#workspaceStorageRoot, registration.id);
    return {
      ...registration,
      ...(gameRoot === undefined ? {} : { gameRoot }),
      ...(registration.artifactRoot !== undefined || storageBase === undefined
        ? {}
        : { artifactRoot: path.join(storageBase, 'artifacts') }),
      ...(registration.cacheRoot !== undefined || storageBase === undefined
        ? {}
        : { cacheRoot: path.join(storageBase, 'cache') }),
    };
  }

  private async discoverModWorkspaces(): Promise<void> {
    const registrations: WorkspaceRegistration[] = [];
    for (const modRoot of this.#modRoots) {
      const directory = await opendir(modRoot);
      for await (const entry of directory) {
        if (entry.name.startsWith('.') || entry.isSymbolicLink() || !entry.isDirectory()) continue;
        const lexicalCandidate = path.normalize(path.join(modRoot, entry.name));
        if (!isWithin(modRoot, lexicalCandidate)) continue;
        const candidateStatus = await lstat(lexicalCandidate).catch(() => undefined);
        if (
          candidateStatus === undefined ||
          candidateStatus.isSymbolicLink() ||
          !candidateStatus.isDirectory()
        ) {
          continue;
        }
        const candidate = await canonicalPath(lexicalCandidate);
        if (!isWithin(modRoot, candidate)) continue;
        if ([...this.#byId.values()].some((workspace) => workspace.modRoot === candidate)) continue;
        if (this.#byId.size + registrations.length >= WORKSPACE_MAX_REGISTRATIONS) {
          throw new ServiceError(
            'WORKSPACE_REGISTRATION_LIMIT',
            'Workspace registration limit has been reached',
          );
        }
        const id = discoveredWorkspaceId(candidate);
        const registration = workspaceRegistrationSchema.parse({
          id,
          name: entry.name.slice(0, 200),
          root: candidate,
          kind: 'mod',
        });
        registrations.push(this.withGlobalWorkspaceDefaults(registration));
      }
    }

    registrations.sort((left, right) => compareCodeUnits(left.id, right.id));
    for (const registration of registrations) {
      if (this.#byId.has(registration.id)) {
        throw new ServiceError('WORKSPACE_DUPLICATE', `Duplicate workspace ID: ${registration.id}`);
      }
      const workspace = await this.resolveRegistration(registration);
      this.assertWorkspaceIsolation(workspace);
      this.#byId.set(workspace.id, workspace);
      this.#discoveredWorkspaceIds.add(workspace.id);
    }
  }

  list(principal?: string): ResolvedWorkspace[] {
    this.#assertUsable();
    return this.#list(principal);
  }

  #list(principal?: string): ResolvedWorkspace[] {
    const allowed = principal === undefined ? undefined : this.allowedWorkspaceIds(principal);
    return [...this.#byId.values()]
      .filter((workspace) => allowed === undefined || allowed.has(workspace.id))
      .sort((a, b) => compareCodeUnits(a.id, b.id));
  }

  /**
   * Re-read the `replace_path` entries of the workspace's mod and dependency descriptors when a
   * descriptor changed since they were last read. A server keeps running while a rewrite such as
   * a new world adds folders to the descriptor, and later scans must hide the replaced folders.
   */
  async refreshDescriptors(workspaceId: string, principal?: string): Promise<void> {
    const workspace = this.get(workspaceId, principal);
    await this.#useHook?.(workspace.id);
    if (workspace.registration.kind === 'game') return;
    const dependencies = workspace.registration.dependencies;
    for (const root of workspace.roots) {
      if (root.kind !== 'mod' && root.kind !== 'dependency') continue;
      const descriptor = path.join(root.path, 'descriptor.mod');
      const stamp = await lstat(descriptor).then(
        (metadata) => `${metadata.size}:${metadata.mtimeMs}`,
        () => 'missing',
      );
      const key = `${workspace.id}\0${root.path}`;
      if (this.#descriptorStamps.get(key) === stamp) continue;
      this.#descriptorStamps.set(key, stamp);
      const index = workspace.dependencyRoots.indexOf(root.path);
      const configured =
        root.kind === 'mod'
          ? workspace.registration.replacePaths
          : (dependencies[index]?.replacePaths ?? []);
      root.replacePaths = [
        ...new Set([...configured, ...(await descriptorReplacePaths(root.path))]),
      ];
    }
  }

  get(workspaceId: string, principal?: string): ResolvedWorkspace {
    const resolvedWorkspaceId = this.resolveWorkspaceId(workspaceId, principal);
    if (principal !== undefined && !this.allowedWorkspaceIds(principal).has(resolvedWorkspaceId)) {
      throw new ServiceError(
        'WORKSPACE_INACCESSIBLE',
        'Workspace is unavailable to the authenticated principal',
      );
    }
    const workspace = this.#byId.get(resolvedWorkspaceId);
    if (workspace === undefined) {
      if (principal !== undefined) {
        throw new ServiceError(
          'WORKSPACE_INACCESSIBLE',
          'Workspace is unavailable to the authenticated principal',
        );
      }
      throw new ServiceError(
        'WORKSPACE_NOT_REGISTERED',
        `Workspace is not registered: ${resolvedWorkspaceId}`,
      );
    }
    return workspace;
  }

  async resolvePath(
    workspaceId: string,
    relativePath: string,
    access: RootAccess,
    rootKinds?: readonly RootKind[],
    principal?: string,
  ): Promise<{ path: string; root: ResolvedRoot }> {
    // The engine checks the path, resolves it in the roots and refuses an escape (ADR 0089). Server
    // storage (`.hoi4-agent`, artifacts, cache) holds other principals' proposals and journals; it
    // is never mod source, for reads as well as writes.
    const workspace = await this.getAfterPathCheck(workspaceId, relativePath, principal);
    const resolved = await engineResolvePath({
      relativePath,
      access,
      roots: workspace.roots,
      ...(rootKinds === undefined ? {} : { rootKinds: [...rootKinds] }),
      reserved: [workspace.artifactRoot, workspace.cacheRoot],
    });
    if (resolved !== undefined && 'refusal' in resolved)
      throw pathRefusal(resolved.refusal, relativePath);
    if (resolved !== undefined)
      return { path: resolved.path, root: workspace.roots[resolved.root]! };
    throw new ServiceError(
      access === 'write' ? 'PATH_WRITE_OUTSIDE_ROOTS' : 'PATH_NOT_FOUND_IN_ROOTS',
      `Path cannot be resolved for ${access} access`,
      { workspaceId, relativePath, rootKinds },
    );
  }

  async resolvePathInRoot(
    workspaceId: string,
    relativePath: string,
    rootKind: RootKind,
    loadOrder: number,
    principal?: string,
  ): Promise<{ path: string; root: ResolvedRoot }> {
    const workspace = await this.getAfterPathCheck(workspaceId, relativePath, principal);
    const root = workspace.roots.find(
      (candidate) => candidate.kind === rootKind && candidate.loadOrder === loadOrder,
    );
    if (root === undefined) {
      await refuseUnsafeRelativePath(relativePath);
      throw new ServiceError('PATH_ROOT_NOT_FOUND', 'Configured source root no longer exists', {
        workspaceId,
        rootKind,
        loadOrder,
      });
    }
    const resolved = await engineResolvePath({
      relativePath,
      access: 'read',
      roots: [root],
      inRoot: true,
    });
    if (resolved !== undefined && 'refusal' in resolved)
      throw pathRefusal(resolved.refusal, relativePath);
    if (resolved !== undefined) return { path: resolved.path, root };
    throw new ServiceError(
      'PATH_NOT_FOUND_IN_ROOT',
      'Path cannot be resolved in the selected source root',
      {
        workspaceId,
        relativePath,
        rootKind,
        loadOrder,
      },
    );
  }

  /**
   * `get`, except that an unsafe relative path is refused first, as the path check ran before the
   * workspace lookup when it was TypeScript.
   */
  private async getAfterPathCheck(
    workspaceId: string,
    relativePath: string,
    principal?: string,
  ): Promise<ResolvedWorkspace> {
    let workspace: ResolvedWorkspace;
    try {
      workspace = this.get(workspaceId, principal);
    } catch (error) {
      await refuseUnsafeRelativePath(relativePath);
      throw error;
    }
    await this.#useHook?.(workspace.id);
    return workspace;
  }

  private allowedWorkspaceIds(principal: string): Set<string> {
    const token = this.configuration.http.tokens.find((entry) => entry.principal === principal);
    const oauth = this.configuration.http.principals.find((entry) => entry.principal === principal);
    return new Set([
      ...(token?.workspaceIds ?? []),
      ...(oauth?.workspaceIds ?? []),
      ...(this.discoveredModsAllowed(principal) ? this.#discoveredWorkspaceIds : []),
    ]);
  }

  private discoveredModsAllowed(principal: string): boolean {
    return (
      this.configuration.http.tokens.some(
        (entry) => entry.principal === principal && entry.allowDiscoveredMods,
      ) ||
      this.configuration.http.principals.some(
        (entry) => entry.principal === principal && entry.allowDiscoveredMods,
      )
    );
  }

  private assertWorkspaceIsolation(workspace: ResolvedWorkspace): void {
    const readRoots = workspace.roots.filter((root) =>
      ['game', 'dlc', 'dependency', 'fixture'].includes(root.kind),
    );
    const ownedRoots = workspace.roots.filter((root) =>
      ['mod', 'artifact', 'cache'].includes(root.kind),
    );
    for (const existing of this.#byId.values()) {
      if (existing.roots.some((root) => pathsOverlap(workspace.modRoot, root.path))) {
        throw new ServiceError(
          'WORKSPACE_ROOT_OVERLAP',
          'Configured workspace root overlaps another registered workspace root',
          { workspaceId: workspace.id },
        );
      }
      if (
        ownedRoots.some((owned) =>
          existing.roots.some((existingRoot) => pathsOverlap(owned.path, existingRoot.path)),
        )
      ) {
        throw new ServiceError(
          'WORKSPACE_GENERATED_ROOT_OVERLAP',
          'Workspace-owned source or generated storage overlaps another registered workspace',
          { workspaceId: workspace.id },
        );
      }
      const protectedRoots = existing.roots.filter((root) =>
        ['mod', 'artifact', 'cache'].includes(root.kind),
      );
      if (
        readRoots.some((requestedRoot) =>
          protectedRoots.some((root) => pathsOverlap(requestedRoot.path, root.path)),
        )
      ) {
        throw new ServiceError(
          'WORKSPACE_SOURCE_OVERLAP',
          'Configured source root overlaps another workspace-owned root',
          { workspaceId: workspace.id },
        );
      }
    }
  }

  private async resolveRegistration(
    registration: WorkspaceRegistration,
  ): Promise<ResolvedWorkspace> {
    const modRoot = await canonicalPath(registration.root);
    if (!(await exists(modRoot))) {
      throw new ServiceError(
        'WORKSPACE_ROOT_MISSING',
        `Workspace root does not exist: ${registration.root}`,
      );
    }
    const gameRoot =
      registration.gameRoot === undefined ? undefined : await canonicalPath(registration.gameRoot);
    const dependencyRegistrations =
      registration.dependencies.length > 0
        ? registration.dependencies
        : registration.dependencyRoots.map((root) => ({ root, replacePaths: [] }));
    const dependencyRoots = await Promise.all(
      dependencyRegistrations.map(({ root }) => canonicalPath(root)),
    );
    // Descriptor `replace_path` entries join any configured ones, as the engine applies them.
    const replacePathsFor = async (root: string, configured: readonly string[]) => [
      ...new Set([...configured, ...(await descriptorReplacePaths(root))]),
    ];
    const modReplacePaths =
      registration.kind === 'game' ? [] : await replacePathsFor(modRoot, registration.replacePaths);
    const dependencyReplacePaths = await Promise.all(
      dependencyRoots.map((root, index) =>
        replacePathsFor(root, dependencyRegistrations[index]!.replacePaths),
      ),
    );
    if (
      registration.kind !== 'mod' &&
      (registration.artifactRoot === undefined || registration.cacheRoot === undefined)
    ) {
      throw new ServiceError(
        'WORKSPACE_GENERATED_ROOT_REQUIRED',
        'Read-only game and dependency workspaces require explicit operator-owned storage roots',
        { workspaceId: registration.id },
      );
    }
    const artifactRoot = await canonicalPath(
      registration.artifactRoot ?? path.join(modRoot, '.hoi4-agent', 'artifacts'),
    );
    const cacheRoot = await canonicalPath(
      registration.cacheRoot ?? path.join(modRoot, '.hoi4-agent', 'cache'),
    );
    const fixtureRoot =
      registration.fixtureRoot === undefined
        ? undefined
        : await canonicalPath(registration.fixtureRoot);
    const wikiRoot =
      registration.wikiRoot === undefined ? undefined : await canonicalPath(registration.wikiRoot);
    const scriptDocsRoot =
      registration.scriptDocsRoot === undefined
        ? undefined
        : await canonicalPath(registration.scriptDocsRoot);
    const generatedAllowed = (candidate: string, generatedKind: 'artifacts' | 'cache'): boolean =>
      (registration.kind === 'mod' &&
        isWithin(path.join(modRoot, '.hoi4-agent', generatedKind), candidate)) ||
      this.#storageRoots.some((root) => isWithin(root, candidate));
    if (!generatedAllowed(artifactRoot, 'artifacts')) {
      throw new ServiceError(
        'WORKSPACE_GENERATED_ROOT_ESCAPE',
        'Artifact storage must be inside the writable mod or a configured storage root',
        { workspaceId: registration.id },
      );
    }
    if (!generatedAllowed(cacheRoot, 'cache')) {
      throw new ServiceError(
        'WORKSPACE_GENERATED_ROOT_ESCAPE',
        'Cache storage must be inside the writable mod or a configured storage root',
        { workspaceId: registration.id },
      );
    }
    if (pathsOverlap(artifactRoot, cacheRoot)) {
      throw new ServiceError(
        'WORKSPACE_GENERATED_ROOT_OVERLAP',
        'Artifact and cache storage roots must be distinct and non-overlapping',
        { workspaceId: registration.id },
      );
    }
    for (const sourceRoot of [gameRoot, ...dependencyRoots, fixtureRoot].filter(
      (value): value is string => value !== undefined,
    )) {
      if (!(await exists(sourceRoot))) {
        throw new ServiceError(
          'WORKSPACE_SOURCE_ROOT_MISSING',
          'Configured game, dependency, or fixture root does not exist',
          { workspaceId: registration.id },
        );
      }
    }
    const sourceRoots = [gameRoot, ...dependencyRoots, fixtureRoot].filter(
      (value): value is string => value !== undefined,
    );
    for (const [index, sourceRoot] of sourceRoots.entries()) {
      if (
        pathsOverlap(modRoot, sourceRoot) ||
        sourceRoots
          .slice(0, index)
          .some((existingSourceRoot) => pathsOverlap(sourceRoot, existingSourceRoot))
      ) {
        throw new ServiceError(
          'WORKSPACE_INTERNAL_ROOT_OVERLAP',
          'Workspace source roots must be distinct and non-overlapping',
          { workspaceId: registration.id },
        );
      }
    }
    for (const generatedRoot of [artifactRoot, cacheRoot]) {
      if (
        (registration.kind !== 'mod' && pathsOverlap(modRoot, generatedRoot)) ||
        (registration.kind === 'mod' &&
          !isWithin(modRoot, generatedRoot) &&
          pathsOverlap(modRoot, generatedRoot)) ||
        sourceRoots.some((sourceRoot) => pathsOverlap(sourceRoot, generatedRoot))
      ) {
        throw new ServiceError(
          'WORKSPACE_GENERATED_SOURCE_OVERLAP',
          'Generated storage must not overlap a source root',
          { workspaceId: registration.id },
        );
      }
    }
    if (
      this.#serverStateRoot !== undefined &&
      [
        modRoot,
        ...sourceRoots,
        artifactRoot,
        cacheRoot,
        ...[wikiRoot, scriptDocsRoot].filter((root): root is string => root !== undefined),
      ].some((root) => pathsOverlap(this.#serverStateRoot!, root))
    ) {
      throw new ServiceError(
        'SERVER_STATE_ROOT_OVERLAP',
        'Server state root must not overlap a workspace source or generated-storage root',
        { workspaceId: registration.id },
      );
    }
    await mkdir(artifactRoot, { recursive: true });
    await mkdir(cacheRoot, { recursive: true });

    // Load order follows the engine: base game, DLC by internal ID, dependencies, then the
    // workspace's own root. A game workspace is itself the base, so its DLC follow it.
    const dlcBase = registration.kind === 'game' ? modRoot : gameRoot;
    const dlcLayers =
      dlcBase === undefined || !registration.includeGameDlc ? [] : await discoverDlcLayers(dlcBase);
    const dependencyOffset = registration.kind === 'game' ? 0 : dlcLayers.length;
    const primaryOrder = dependencyRoots.length + dependencyOffset + 1;
    const firstDlcOrder = registration.kind === 'game' ? primaryOrder + 1 : 1;
    const generatedOrder = dependencyRoots.length + dlcLayers.length + 2;
    const roots: ResolvedRoot[] = [
      {
        kind: registration.kind,
        path: modRoot,
        writable: registration.kind === 'mod',
        loadOrder: primaryOrder,
        replacePaths: modReplacePaths,
      },
      ...dependencyRoots.map((dependency, index) => ({
        kind: 'dependency' as const,
        path: dependency,
        writable: false,
        loadOrder: index + 1 + dependencyOffset,
        replacePaths: dependencyReplacePaths[index]!,
      })),
      ...dlcLayers.map((layer, index) => ({
        kind: 'dlc' as const,
        path: layer.path,
        writable: false,
        loadOrder: firstDlcOrder + index,
        replacePaths: [],
        label: layer.folder,
      })),
      ...(gameRoot === undefined
        ? []
        : [
            {
              kind: 'game' as const,
              path: gameRoot,
              writable: false,
              loadOrder: 0,
              replacePaths: [],
            },
          ]),
      {
        kind: 'artifact',
        path: artifactRoot,
        writable: true,
        loadOrder: generatedOrder,
        replacePaths: [],
      },
      {
        kind: 'cache',
        path: cacheRoot,
        writable: true,
        loadOrder: generatedOrder,
        replacePaths: [],
      },
      ...(fixtureRoot === undefined
        ? []
        : [
            {
              kind: 'fixture' as const,
              path: fixtureRoot,
              writable: false,
              loadOrder: 0,
              replacePaths: [],
            },
          ]),
    ];

    for (const root of roots) {
      root.path = await canonicalPath(root.path);
      root.identityReplacePaths = root.replacePaths;
    }
    const workspaceBase = {
      id: registration.id,
      name: registration.name,
      registration,
      roots,
      modRoot,
      ...(gameRoot === undefined ? {} : { gameRoot }),
      dependencyRoots,
      dlcLayers,
      artifactRoot,
      cacheRoot,
      ...(fixtureRoot === undefined ? {} : { fixtureRoot }),
      ...(wikiRoot === undefined ? {} : { wikiRoot }),
      ...(scriptDocsRoot === undefined ? {} : { scriptDocsRoot }),
      writeEnabled: registration.kind === 'mod',
    };
    const workspaceIdentity = resolvedWorkspaceIdentity(workspaceBase);
    return {
      ...workspaceBase,
      workspaceIdentity,
      ownerIdentity: configuredOwnerIdentity(workspaceIdentity),
    };
  }
}
