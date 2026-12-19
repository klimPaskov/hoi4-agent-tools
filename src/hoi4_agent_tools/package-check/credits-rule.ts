import { lstat } from 'node:fs/promises';
import path from 'node:path';
import { hashCanonical, sha256Bytes } from '../core/canonical.js';
import type { CoreEngine } from '../core/engine.js';
import { ServiceError } from '../core/result.js';
import { prepareSource, readBoundedFile, verifySource } from '../core/scanner.js';
import type { ResolvedWorkspace, RootKind } from '../core/workspace.js';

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

const MAX_CREDITS_FILE_BYTES = 64 * 1024 * 1024;
const CREDITS_ROOT_KINDS = [
  'game',
  'dlc',
  'dependency',
  'mod',
] as const satisfies readonly RootKind[];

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

export interface InterfaceCreditsResult {
  violation?: InterfaceCreditsViolation;
  /** Hashes of the credits files and replacement policy this rule evaluated. */
  sourceHashes: Record<string, string>;
  /** Revision of the credits inputs, combined with the scan revision by package check. */
  revision?: string;
}

/** Count logical lines; a final newline ends the last line and is not a line of its own. */
export function interfaceCreditsLines(bytes: Buffer): number {
  let start = 0;
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) start = 3;
  if (start >= bytes.length) return 0;
  let lines = 0;
  let index = start;
  while (index < bytes.length) {
    const byte = bytes[index]!;
    if (byte === 0x0d) {
      lines += 1;
      index += bytes[index + 1] === 0x0a ? 2 : 1;
    } else if (byte === 0x0a) {
      lines += 1;
      index += 1;
    } else {
      index += 1;
    }
  }
  const last = bytes[bytes.length - 1]!;
  if (last !== 0x0a && last !== 0x0d) lines += 1;
  return lines;
}

function normalizeFolder(value: string): string {
  return value
    .trim()
    .replaceAll('\\', '/')
    .replace(/^\/+|\/+$/gu, '')
    .toLowerCase();
}

async function readGameCredits(
  workspace: ResolvedWorkspace,
  signal?: AbortSignal,
): Promise<{ lines: number; sha256: string } | undefined> {
  const gameRoot = workspace.roots.find((root) => root.kind === 'game');
  if (gameRoot === undefined) return undefined;
  let source: Awaited<ReturnType<typeof prepareSource>> | undefined;
  try {
    // Match iterateFiles: links and special files are unsupported baseline sources, not follows.
    const absolutePath = path.join(gameRoot.path, INTERFACE_CREDITS_PATH);
    const directory = await lstat(path.dirname(absolutePath));
    const entry = await lstat(absolutePath);
    if (!directory.isDirectory() || !entry.isFile()) return undefined;
    source = await prepareSource(gameRoot, INTERFACE_CREDITS_PATH, signal);
    if (!source.metadata.isFile() || source.metadata.size > MAX_CREDITS_FILE_BYTES) {
      return undefined;
    }
    const bytes = await readBoundedFile(source.handle, source.metadata.size, signal);
    await verifySource(gameRoot, source);
    if (bytes.length !== source.metadata.size) return undefined;
    return { lines: interfaceCreditsLines(bytes), sha256: sha256Bytes(bytes) };
  } catch (error) {
    if ((error as Error).name === 'AbortError' || signal?.aborted === true) throw error;
    if (error instanceof ServiceError) throw error;
    return undefined;
  } finally {
    await source?.handle.close();
  }
}

/**
 * Check whether the active `interface/credits.txt` has fewer lines than the installed game's copy.
 * Roots are resolved with the same load order and `replace_path` hiding as the shared scanner, so
 * a dependency override or a dependency `replace_path` is covered. Returns the credits input
 * hashes and revision so package check can bind its report and artifact provenance to them.
 */
export async function checkInterfaceCredits(
  engine: CoreEngine,
  workspaceId: string,
  principal?: string,
  signal?: AbortSignal,
): Promise<InterfaceCreditsResult> {
  const workspace = engine.resolver.get(workspaceId, principal);
  if (workspace.registration.kind !== 'mod') return { sourceHashes: {} };
  signal?.throwIfAborted();
  const creditsScan = await engine.scanFiles(
    workspaceId,
    { patterns: [INTERFACE_CREDITS_PATH], rootKinds: CREDITS_ROOT_KINDS },
    principal,
    signal,
  );
  signal?.throwIfAborted();
  const candidates = creditsScan.files.filter(
    (file) => file.relativePath.toLowerCase() === INTERFACE_CREDITS_PATH.toLowerCase(),
  );
  let active = candidates[0];
  for (const file of candidates) {
    if (active === undefined || file.loadOrder > active.loadOrder) active = file;
  }
  const gameCredits = await readGameCredits(workspace, signal);
  const interfaceOwners = workspace.roots
    .filter((root) => root.kind === 'mod' || root.kind === 'dependency')
    .map((root) => ({
      kind: root.kind,
      loadOrder: root.loadOrder,
      replaceInterface: [
        ...new Set(root.replacePaths.map(normalizeFolder).filter((value) => value === 'interface')),
      ].sort(),
    }))
    .sort((left, right) => left.loadOrder - right.loadOrder);
  const hasInterfaceReplace = interfaceOwners.some((owner) => owner.replaceInterface.length > 0);
  if (creditsScan.files.length === 0 && gameCredits === undefined && !hasInterfaceReplace) {
    return { sourceHashes: {} };
  }
  const sourceHashes: Record<string, string> = {};
  for (const file of creditsScan.files) sourceHashes[`before:${file.displayPath}`] = file.sha256;
  if (gameCredits !== undefined) {
    sourceHashes[`before:game:${INTERFACE_CREDITS_PATH}`] = gameCredits.sha256;
  }
  sourceHashes['before:credits:replace-paths'] = hashCanonical(interfaceOwners);
  const revision = hashCanonical({
    scan: creditsScan.revision,
    game: gameCredits?.sha256 ?? null,
    policy: interfaceOwners,
  });
  if (gameCredits === undefined || gameCredits.lines === 0) {
    return { sourceHashes, revision };
  }
  const threshold = gameCredits.lines;
  const lines = active === undefined ? 0 : interfaceCreditsLines(active.bytes);
  if (lines >= threshold) return { sourceHashes, revision };
  const gameBuild = INTERFACE_CREDITS_RULE.evidence.gameBuild;
  const suggestion = INTERFACE_CREDITS_RULE.suggestion;
  const reason =
    active === undefined
      ? `a replace_path covering interface leaves ${lines} of the game's ${threshold} lines (build ${gameBuild}); ${suggestion}`
      : `${INTERFACE_CREDITS_PATH} has ${lines} of the game's ${threshold} lines (build ${gameBuild}); ${suggestion}`;
  const fix = `${suggestion[0]!.toUpperCase()}${suggestion.slice(1)}`;
  const message =
    active === undefined
      ? `A replace_path covering interface unloads the game's ${INTERFACE_CREDITS_PATH} and the mod supplies no replacement: 0 lines loaded, fewer than the ${threshold} lines in the installed game's file (game build ${gameBuild}). ${fix}`
      : `${INTERFACE_CREDITS_PATH} has ${lines} lines, fewer than the ${threshold} lines in the installed game's file (game build ${gameBuild}). ${fix}`;
  return {
    violation: { lines, threshold, gameBuild, reason: reason.slice(0, 256), message, suggestion },
    sourceHashes,
    revision,
  };
}
