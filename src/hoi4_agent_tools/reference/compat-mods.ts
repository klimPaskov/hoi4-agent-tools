import { lstat, readFile } from 'node:fs/promises';
import path from 'node:path';
import type { CoreEngine } from '../core/engine.js';
import { ServiceError } from '../core/result.js';
import { parseClausewitz } from '../core/source/parser.js';
import {
  canonicalPath,
  pathsOverlap,
  readModDescriptor,
  type ResolvedWorkspace,
} from '../core/workspace.js';

/**
 * The mods `hoi4.compat_check` compares against (issue 348): a registered mod workspace, or a mod
 * read in place from an absolute path to its folder or to a launcher `.mod` file. A mod given by
 * path is never registered and never written: its folder only reaches `hoi4-engine check`, which
 * reads, and a listing of the folders its descriptor replaces.
 */
export interface CompatMod {
  /** A workspace id, or `path:<folder name>` for a mod read by path. */
  id: string;
  name: string;
  modRoot: string;
  /** Loaded before the mod when it is the checked one. */
  dependencyRoots: readonly string[];
  /** The registered workspace, when the mod is one. */
  workspaceId?: string;
}

const MAX_MOD_FILE_BYTES = 64 * 1024;
/** Folders a mod folder holds; a folder with none of them and no descriptor is not a mod. */
const MOD_MARKERS = [
  'descriptor.mod',
  'common',
  'events',
  'history',
  'interface',
  'localisation',
  'localization',
  'gfx',
  'map',
];

export function compatModFromWorkspace(workspace: ResolvedWorkspace): CompatMod {
  return {
    id: workspace.id,
    name: workspace.name,
    modRoot: workspace.modRoot,
    dependencyRoots: workspace.dependencyRoots,
    workspaceId: workspace.id,
  };
}

/** True when `value` names a mod by path rather than by workspace id or folder name. */
export function isModPath(value: string): boolean {
  return path.isAbsolute(value) || path.win32.isAbsolute(value) || /\.mod$/iu.test(value);
}

function refuse(code: string, message: string): never {
  throw new ServiceError(code, message);
}

/** The folder a launcher `.mod` file names with `path`; an `archive` mod cannot be read in place. */
async function folderOfModFile(file: string): Promise<{ folder: string; name?: string }> {
  const metadata = await lstat(file);
  if (!metadata.isFile() || metadata.size > MAX_MOD_FILE_BYTES)
    refuse('COMPAT_OTHER_PATH_INVALID', 'The .mod file is not a plain file of at most 64 KiB');
  const document = parseClausewitz(await readFile(file), file);
  let folder: string | undefined;
  let name: string | undefined;
  let archive = false;
  for (const entry of document.root.entries) {
    if (entry.type !== 'assignment' || entry.value.type !== 'scalar') continue;
    const key = entry.key.value.toLowerCase();
    if (key === 'path') folder = entry.value.value;
    else if (key === 'name') name = entry.value.value.slice(0, 256);
    else if (key === 'archive') archive = true;
  }
  if (folder === undefined || folder.trim() === '')
    refuse(
      archive ? 'COMPAT_OTHER_ARCHIVE' : 'COMPAT_OTHER_PATH_INVALID',
      archive
        ? 'The .mod file names a zip archive; give the unpacked mod folder instead'
        : 'The .mod file has no path',
    );
  // The launcher writes `path="mod/name"` relative to the game's user folder, the folder above
  // the one holding the .mod file, or an absolute path for Workshop and local copies.
  const resolved = path.isAbsolute(folder)
    ? folder
    : path.resolve(path.dirname(path.dirname(file)), folder);
  return { folder: resolved, ...(name === undefined ? {} : { name }) };
}

/**
 * Resolve an absolute path to a mod folder or `.mod` file into a mod read in place. Remote
 * principals are refused: a remote grant names workspaces, and a host path would widen it.
 */
export async function resolveModPath(
  engine: CoreEngine,
  workspace: ResolvedWorkspace,
  value: string,
  principal?: string,
): Promise<CompatMod> {
  if (principal !== undefined)
    refuse(
      'COMPAT_OTHER_PATH_REMOTE',
      'A remote client names other mods by workspace id; host paths are for local clients only',
    );
  if (value.includes('\0') || !path.isAbsolute(value))
    refuse('COMPAT_OTHER_PATH_INVALID', 'A mod path must be absolute');
  let folder = value;
  let fileName: string | undefined;
  let stat = await lstat(value).catch(() => undefined);
  if (stat === undefined) refuse('COMPAT_OTHER_PATH_MISSING', 'The mod path does not exist');
  if (stat.isFile() && /\.mod$/iu.test(value)) {
    const named = await folderOfModFile(await canonicalPath(value));
    folder = named.folder;
    fileName = named.name;
    stat = await lstat(folder).catch(() => undefined);
    if (stat === undefined)
      refuse('COMPAT_OTHER_PATH_MISSING', 'The folder the .mod file names does not exist');
  }
  const root = await canonicalPath(folder);
  if (!(await lstat(root)).isDirectory())
    refuse('COMPAT_OTHER_PATH_INVALID', 'A mod path must be a mod folder or a .mod file');

  const resolver = engine.resolver;
  // A registered mod given by its folder is that workspace, with its own grant and dependencies.
  const registered = resolver.list(principal).find((candidate) => candidate.modRoot === root);
  if (registered !== undefined) {
    if (registered.registration.kind !== 'mod')
      refuse('COMPAT_OTHER_NOT_A_MOD', 'The other workspace is not a mod');
    return compatModFromWorkspace(registered);
  }
  const configuration = resolver.config();
  const guarded = [
    ...resolver
      .list(principal)
      .flatMap((candidate) =>
        candidate.roots
          .filter(
            (root) => root.kind === 'mod' || root.kind === 'artifact' || root.kind === 'cache',
          )
          .map((root) => root.path),
      ),
    workspace.artifactRoot,
    workspace.cacheRoot,
    ...(workspace.gameRoot === undefined ? [] : [workspace.gameRoot]),
    ...(await Promise.all(
      [configuration.serverStateRoot, configuration.workspaceStorageRoot]
        .filter((root): root is string => root !== undefined)
        .map((root) => canonicalPath(root)),
    )),
  ];
  if (guarded.some((guard) => pathsOverlap(guard, root)))
    refuse(
      'COMPAT_OTHER_PATH_OVERLAP',
      'The mod path overlaps a registered mod, the game or server storage; name a registered mod by its workspace id',
    );
  const markers = await Promise.all(
    MOD_MARKERS.map((marker) =>
      lstat(path.join(root, marker)).then(
        () => true,
        () => false,
      ),
    ),
  );
  if (!markers.some(Boolean))
    refuse(
      'COMPAT_OTHER_NOT_A_MOD',
      'The folder has no descriptor.mod and no game content folders',
    );
  const descriptor = await readModDescriptor(root);
  const folderName = path.basename(root);
  return {
    id: `path:${folderName}`.slice(0, 64),
    name: (descriptor?.name ?? fileName ?? folderName).slice(0, 256),
    modRoot: root,
    dependencyRoots: [],
  };
}

/**
 * Resolve the other mod of mode mod, or one mod of a playset: a registered mod the principal may
 * read, or a mod folder or `.mod` file given by absolute path.
 */
export async function resolveCompatMod(
  engine: CoreEngine,
  workspace: ResolvedWorkspace,
  value: string,
  principal?: string,
): Promise<CompatMod> {
  const mod = isModPath(value)
    ? await resolveModPath(engine, workspace, value, principal)
    : (() => {
        const id = engine.resolver.resolveWorkspaceId(value, principal);
        const resolved = engine.resolver.get(id, principal);
        if (resolved.registration.kind !== 'mod')
          refuse('COMPAT_OTHER_NOT_A_MOD', 'The other workspace is not a mod');
        return compatModFromWorkspace(resolved);
      })();
  if (mod.workspaceId === workspace.id || mod.modRoot === workspace.modRoot)
    refuse('COMPAT_OTHER_IS_SELF', 'The other mod is the mod being checked');
  return mod;
}
