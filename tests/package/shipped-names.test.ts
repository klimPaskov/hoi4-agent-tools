import { readFile, readdir, stat } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { npmInvocation, runCommand } from '../../scripts/distribution/package-fixture.js';
import { npmPackResults } from '../../scripts/distribution/npm-pack-json.js';

/**
 * Names of real, unreleased mods and places that no published file may carry. The package is
 * public: a changelog entry, a doc, a schema or the built code uses an invented name of the same
 * shape instead. The repository is public too, so the names are kept only as SHA-256 hashes of the
 * lower-case word. A file's text is split into words (at every non-letter and at each lower-to-upper
 * case change), and each distinct word is hashed and compared. A name joined to other letters in one
 * lower-case run is not found. To add a name, hash its lower-case form and add the hex digest here.
 */
const REFUSED_NAME_HASHES = new Set([
  '009dba7e54048b56a2bd3725cdf85248242cac1045ffd5011fc99b03e1ae9a3c',
  '09d2b64c387acc00d5aa7627700e6b3ecd4b896696acd6d3528b5fd07374c74e',
]);

function wordHash(word: string): string {
  return createHash('sha256').update(word.toLowerCase()).digest('hex');
}

/** Distinct words of a text, split at non-letters and at a lower-to-upper case change. */
function words(text: string): Set<string> {
  const found = new Set<string>();
  for (const run of text.split(/[^\p{L}]+/u)) {
    for (const word of run.split(/(?<=\p{Ll})(?=\p{Lu})/u))
      if (word !== '') found.add(word.toLowerCase());
  }
  return found;
}

/** The first refused name's hash found in the text, or null. */
function refusedHit(text: string): string | null {
  for (const word of words(text)) {
    const hash = wordHash(word);
    if (REFUSED_NAME_HASHES.has(hash)) return hash.slice(0, 12);
  }
  return null;
}

const root = path.resolve(import.meta.dirname, '..', '..');

async function sourceFiles(directory: string): Promise<string[]> {
  const found: string[] = [];
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const full = path.join(directory, entry.name);
    if (entry.isDirectory()) found.push(...(await sourceFiles(full)));
    else found.push(full);
  }
  return found;
}

async function packedPaths(): Promise<string[]> {
  const [executable, args] = npmInvocation(['pack', '--dry-run', '--ignore-scripts', '--json']);
  const { stdout } = await runCommand(executable, args, {
    cwd: root,
    env: { ...process.env },
    timeoutMs: 120_000,
  });
  const [packed] = npmPackResults(stdout) as Array<{ files: Array<{ path: string }> }>;
  return (packed?.files ?? []).map(({ path: filePath }) => filePath);
}

describe('names in the published package', () => {
  it('keeps every refused name out of each file the package ships', async () => {
    const listed = await packedPaths();
    // npm 12 leaves the shrinkwrap out of a pack; it ships through the release's npm 11.
    const shipped = new Set(listed);
    shipped.add('npm-shrinkwrap.json');
    // dist/ is built from src/, so a name in the sources reaches the built code even before a build.
    for (const file of await sourceFiles(path.join(root, 'src')))
      shipped.add(path.relative(root, file).replaceAll('\\', '/'));
    expect(shipped.has('CHANGELOG.md')).toBe(true);
    expect([...shipped].some((file) => file.startsWith('docs/'))).toBe(true);

    const offenders: string[] = [];
    for (const file of [...shipped].sort()) {
      const absolute = path.join(root, file);
      if (
        !(await stat(absolute).then(
          (details) => details.isFile(),
          () => false,
        ))
      )
        continue;
      const text = (await readFile(absolute)).toString('latin1');
      const hit = refusedHit(text);
      if (hit !== null) offenders.push(`${file} (name hash ${hit})`);
    }
    expect(offenders).toEqual([]);
  });

  it('finds a refused name in any letter case and inside camel-case words', () => {
    // An invented name stands in for a refused one: the matching does not depend on the list.
    const invented = wordHash('harlow');
    REFUSED_NAME_HASHES.add(invented);
    try {
      expect(refusedHit('near HARLOW skerry')).toBe(invented.slice(0, 12));
      expect(refusedHit('the Harlow test island')).toBe(invented.slice(0, 12));
      expect(refusedHit('const harlowBench = 1')).toBe(invented.slice(0, 12));
      expect(refusedHit('const benchHarlow = 1')).toBe(invented.slice(0, 12));
      expect(refusedHit('harlowe and charlow')).toBeNull();
    } finally {
      REFUSED_NAME_HASHES.delete(invented);
    }
    expect(REFUSED_NAME_HASHES.size).toBe(2);
  });
});
