import { readFile } from 'node:fs/promises';
import { ServiceError } from '../core/result.js';
import type { RootKind, WorkspaceResolver } from '../core/workspace.js';

/**
 * `hoi4.package_check` rule `interface-credits-too-short` (issue #191).
 *
 * Evidence: ZIN lead's report through the coordinator, 14 November 2026 — Linux, game build
 * 1.19.4.2. A mod with an overridden `interface/credits.txt` shorter than about 90 lines made
 * the game abort at the main menu with `std::bad_alloc`; lengthening the file removed the crash.
 * The threshold is not hard-coded: it is the line count of the installed game's own
 * `interface/credits.txt`.
 */
export const INTERFACE_CREDITS_RULE = {
  id: 'interface-credits-too-short',
  severity: 'error' as const,
  evidence: {
    gameBuild: '1.19.4.2',
    platform: 'Linux',
    observedLimitLines: 90,
    report: 'ZIN lead report through the coordinator, 14 November 2026',
  },
  suggestion: "keep the game's line count or do not override interface/credits.txt.",
} as const;

export const INTERFACE_CREDITS_PATH = 'interface/credits.txt';

export interface InterfaceCreditsViolation {
  /** Lines the mod leaves loaded; 0 when a replace_path unloads the game file with no replacement. */
  lines: number;
  /** Line count of the installed game's own interface/credits.txt. */
  threshold: number;
  gameBuild: string;
  /** Short line for the inline notPresent item (max 256 characters). */
  reason: string;
  /** Full error message naming the line count, the threshold and the fix. */
  message: string;
  suggestion: string;
}

/** Count logical lines; a final newline ends the last line and is not a line of its own. */
export function interfaceCreditsLines(bytes: Buffer): number {
  const text = bytes.toString('utf8').replace(/^\uFEFF/u, '');
  if (text.length === 0) return 0;
  const lines = text.split(/\r\n|\n|\r/u);
  if (lines.at(-1) === '') lines.pop();
  return lines.length;
}

function normalizeFolder(value: string): string {
  return value
    .trim()
    .replaceAll('\\', '/')
    .replace(/^\/+|\/+$/gu, '')
    .toLowerCase();
}

async function readCredits(
  resolver: WorkspaceResolver,
  workspaceId: string,
  rootKinds: readonly RootKind[],
  principal?: string,
): Promise<Buffer | undefined> {
  try {
    const resolved = await resolver.resolvePath(
      workspaceId,
      INTERFACE_CREDITS_PATH,
      'read',
      rootKinds,
      principal,
    );
    return await readFile(resolved.path);
  } catch (error) {
    if (error instanceof ServiceError && error.code === 'PATH_NOT_FOUND_IN_ROOTS') return undefined;
    return undefined;
  }
}

/**
 * Check whether the mod overrides the game's `interface/credits.txt` (directly, or through a
 * `replace_path` covering `interface`) with fewer lines than the installed game's copy. Returns
 * undefined when there is no override, no installed game copy to derive the threshold from, or
 * the override is long enough.
 */
export async function checkInterfaceCredits(
  resolver: WorkspaceResolver,
  workspaceId: string,
  principal?: string,
  signal?: AbortSignal,
): Promise<InterfaceCreditsViolation | undefined> {
  const workspace = resolver.get(workspaceId, principal);
  if (workspace.registration.kind !== 'mod') return undefined;
  const modRoot = workspace.roots.find(({ kind }) => kind === 'mod');
  const gameRoot = workspace.roots.find(({ kind }) => kind === 'game');
  if (modRoot === undefined || gameRoot === undefined) return undefined;
  signal?.throwIfAborted();
  const modCredits = await readCredits(resolver, workspaceId, ['mod'], principal);
  const replaceCoversInterface = modRoot.replacePaths.some(
    (value) => normalizeFolder(value) === 'interface',
  );
  if (modCredits === undefined && !replaceCoversInterface) return undefined;
  signal?.throwIfAborted();
  const gameCredits = await readCredits(resolver, workspaceId, ['game'], principal);
  if (gameCredits === undefined) return undefined;
  const threshold = interfaceCreditsLines(gameCredits);
  if (threshold === 0) return undefined;
  const lines = modCredits === undefined ? 0 : interfaceCreditsLines(modCredits);
  if (lines >= threshold) return undefined;
  const gameBuild = INTERFACE_CREDITS_RULE.evidence.gameBuild;
  const suggestion = INTERFACE_CREDITS_RULE.suggestion;
  const reason =
    modCredits === undefined
      ? `a replace_path covering interface leaves ${lines} of the game's ${threshold} lines (build ${gameBuild}); ${suggestion}`
      : `${INTERFACE_CREDITS_PATH} has ${lines} of the game's ${threshold} lines (build ${gameBuild}); ${suggestion}`;
  const fix = `${suggestion[0]!.toUpperCase()}${suggestion.slice(1)}`;
  const message =
    modCredits === undefined
      ? `A replace_path covering interface unloads the game's ${INTERFACE_CREDITS_PATH} and the mod supplies no replacement: 0 lines loaded, fewer than the ${threshold} lines in the installed game's file (game build ${gameBuild}). ${fix}`
      : `${INTERFACE_CREDITS_PATH} has ${lines} lines, fewer than the ${threshold} lines in the installed game's file (game build ${gameBuild}). ${fix}`;
  return { lines, threshold, gameBuild, reason: reason.slice(0, 256), message, suggestion };
}
