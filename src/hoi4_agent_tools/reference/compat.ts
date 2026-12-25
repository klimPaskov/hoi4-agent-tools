import { readFile, stat } from 'node:fs/promises';
import path from 'node:path';
import type { CoreEngine } from '../core/engine.js';
import { callEngineOperation } from '../core/engine-operation.js';
import { operationResultSchema, toolResult } from '../core/operation-result.js';
import { ServiceError, type ServiceResult } from '../core/result.js';
import {
  canonicalPath,
  isWithin,
  readModDescriptor,
  type ResolvedWorkspace,
} from '../core/workspace.js';
import type { CompatCheckRequest } from '../schemas/compat.js';

/**
 * `hoi4.compat_check` is answered by the engine operation `tool.compat_check` (`hoi4-reference`);
 * this side only decides which other mods may be read. A missing engine is `ENGINE_UNAVAILABLE`,
 * with no TypeScript fallback.
 */

/** A total conversion beside a large mod is read twice. */
const COMPAT_TIMEOUT_MS = 900_000;
const WORKSHOP_APP_ID = '394360';
const MAX_DESCRIPTOR_BYTES = 64 * 1024;

/** A mod to read: a registered workspace, or a folder that is only ever read. */
export interface CompatMod {
  id: string;
  name: string;
  modRoot: string;
  dependencyRoots: string[];
}

async function isFile(file: string): Promise<boolean> {
  return stat(file).then(
    (status) => status.isFile(),
    () => false,
  );
}

async function existing(candidate: string): Promise<string | undefined> {
  try {
    await stat(candidate);
    return await canonicalPath(candidate);
  } catch {
    return undefined;
  }
}

/**
 * The folders an unregistered mod may be read from: the configured mod roots and the game's own
 * Steam Workshop folder. Nothing else on the disk is opened for a name given in a tool call.
 */
async function readableRoots(engine: CoreEngine, gameRoot: string | undefined): Promise<string[]> {
  const candidates = [
    ...engine.resolver.config().modRoots,
    ...(gameRoot === undefined
      ? []
      : [path.resolve(gameRoot, '..', '..', 'workshop', 'content', WORKSHOP_APP_ID)]),
  ];
  const roots = await Promise.all(candidates.map(existing));
  return roots.filter((root): root is string => root !== undefined);
}

/** The folder a launcher `.mod` descriptor points at with `path=`. */
async function descriptorTarget(file: string): Promise<string | undefined> {
  if ((await stat(file)).size > MAX_DESCRIPTOR_BYTES) return undefined;
  const target = /^\s*path\s*=\s*"([^"]+)"/mu.exec(await readFile(file, 'utf8'))?.[1];
  // A relative path is relative to the game's documents folder, one above `mod/`.
  return target === undefined ? undefined : path.resolve(path.dirname(file), '..', target);
}

/**
 * The folder `other` names: a Workshop number, a mod folder, or a `.mod` descriptor. Undefined
 * when it names nothing on disk.
 */
async function folderNamed(
  other: string,
  roots: readonly string[],
  gameRoot: string | undefined,
): Promise<string | undefined> {
  let candidates: string[] = [];
  if (path.isAbsolute(other)) candidates = [other];
  else if (/^\d+$/u.test(other) && gameRoot !== undefined)
    candidates = [
      path.resolve(gameRoot, '..', '..', 'workshop', 'content', WORKSHOP_APP_ID, other),
    ];
  else if (/^[^/\\]+\.mod$/u.test(other)) candidates = roots.map((root) => path.join(root, other));
  for (const candidate of candidates) {
    let found = await existing(candidate);
    if (found === undefined) continue;
    const within = (file: string) => roots.some((root) => file !== root && isWithin(root, file));
    const refuse = () =>
      new ServiceError(
        'COMPAT_OTHER_OUTSIDE_ROOTS',
        "A mod given by folder or .mod file must be inside a configured mod root or the game's Workshop folder",
      );
    if (!within(found)) throw refuse();
    if (found.toLowerCase().endsWith('.mod') && (await isFile(found))) {
      const target = await descriptorTarget(found);
      found = target === undefined ? undefined : await existing(target);
      if (found === undefined) return undefined;
      if (!within(found)) throw refuse();
    }
    if (!(await isFile(path.join(found, 'descriptor.mod'))))
      throw new ServiceError('COMPAT_OTHER_NOT_A_MOD', 'The folder has no descriptor.mod');
    return found;
  }
  return undefined;
}

function registered(workspace: ResolvedWorkspace): CompatMod {
  if (workspace.registration.kind !== 'mod')
    throw new ServiceError('COMPAT_OTHER_NOT_A_MOD', 'The other workspace is not a mod');
  return workspace;
}

/**
 * Resolve a mod named in a call: a mod workspace the principal may read, or, for a local caller
 * only, an unregistered mod in a readable folder, which is never written to. A remote principal
 * reads registered workspaces only.
 */
export async function resolveCompatMod(
  engine: CoreEngine,
  workspace: ResolvedWorkspace,
  other: string,
  principal?: string,
): Promise<CompatMod> {
  let unregistered: ServiceError | undefined;
  if (!path.isAbsolute(other)) {
    try {
      const id = engine.resolver.resolveWorkspaceId(other, principal);
      return registered(engine.resolver.get(id, principal));
    } catch (error) {
      if (!(error instanceof ServiceError) || error.code !== 'WORKSPACE_NOT_REGISTERED')
        throw error;
      unregistered = error;
    }
  }
  const notFound = () =>
    unregistered ??
    new ServiceError('WORKSPACE_NOT_REGISTERED', 'No mod workspace or readable mod folder matches');
  if (principal !== undefined) throw notFound();
  const roots = await readableRoots(engine, workspace.gameRoot);
  const folder = await folderNamed(other, roots, workspace.gameRoot);
  if (folder === undefined) throw notFound();
  const known = engine.resolver.list().find(({ modRoot }) => modRoot === folder);
  if (known !== undefined) return registered(known);
  const base = path.basename(folder);
  const descriptor = await readModDescriptor(folder);
  return {
    id: base.slice(0, 64),
    name: (descriptor?.name ?? base).slice(0, 256),
    modRoot: folder,
    dependencyRoots: [],
  };
}

async function otherMod(
  engine: CoreEngine,
  workspace: ResolvedWorkspace,
  other: string,
  principal?: string,
): Promise<CompatMod> {
  const mod = await resolveCompatMod(engine, workspace, other, principal);
  if (mod.modRoot === workspace.modRoot)
    throw new ServiceError('COMPAT_OTHER_IS_SELF', 'The other mod is the mod being checked');
  return mod;
}

async function playsetMods(
  engine: CoreEngine,
  workspace: ResolvedWorkspace,
  names: readonly string[],
  principal?: string,
): Promise<CompatMod[]> {
  const playset: CompatMod[] = [];
  for (const name of names) {
    const mod = await resolveCompatMod(engine, workspace, name, principal);
    if (playset.some(({ modRoot }) => modRoot === mod.modRoot))
      throw new ServiceError('COMPAT_PLAYSET_DUPLICATE', 'The playset names one mod twice');
    playset.push(mod);
  }
  return playset;
}

/** Only what the engine reads of another mod. */
function engineMod({ id, name, modRoot, dependencyRoots }: CompatMod) {
  return { id, name, modRoot, dependencyRoots };
}

export async function checkCompatibility(
  engine: CoreEngine,
  workspace: ResolvedWorkspace,
  input: CompatCheckRequest,
  principal?: string,
  signal?: AbortSignal,
): Promise<ReturnType<typeof toolResult>> {
  const resolved =
    input.mode === 'mod'
      ? {
          otherWorkspace: engineMod(
            await otherMod(engine, workspace, input.other ?? '', principal),
          ),
        }
      : input.mode === 'playset'
        ? {
            playsetWorkspaces: (
              await playsetMods(engine, workspace, input.playset ?? [], principal)
            ).map(engineMod),
          }
        : {};
  const { result } = await callEngineOperation({
    op: 'tool.compat_check',
    body: { arguments: { ...input, ...resolved }, workspace },
    result: operationResultSchema,
    options: { timeoutMs: COMPAT_TIMEOUT_MS, ...(signal === undefined ? {} : { signal }) },
  });
  return toolResult(result as ServiceResult<unknown>, { compact: true });
}
