import { spawnSync } from 'node:child_process';
import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { parseArgs } from 'node:util';
import { canonicalJson, sha256Bytes } from '../src/hoi4_agent_tools/core/canonical.js';
import { parseClausewitz } from '../src/hoi4_agent_tools/core/source/index.js';
import {
  compileFocusTree,
  importFocusTrees,
  layoutFocusTree,
  lintFocusTree,
} from '../src/hoi4_agent_tools/focus/index.js';
import { evaluateFocusLayoutQuality } from '../src/hoi4_agent_tools/focus/quality/index.js';

/**
 * Parity check for the focus tools on the Rust engine (packet at5-focus). Every focus source under
 * the given roots is imported, laid out, scored, linted and compiled twice: by the TypeScript
 * implementation in this package and by the Rust port (`hoi4-focus-write`, through its
 * `parity_dump` example), and each stage is compared as canonical JSON.
 *
 *   npx tsx scripts/focus-parity.ts --dump PATH/TO/parity_dump[.exe] --dir ROOT [--dir ROOT]...
 *       [--limit N] [--include REGEX] [--out FILE]
 *
 * A directory is walked for `*.txt` files under `common/national_focus`. The script exits 1 when
 * any stage differs, and writes the first difference of each stage to `--out`.
 */

const { values } = parseArgs({
  options: {
    dump: { type: 'string' },
    dir: { type: 'string', multiple: true },
    limit: { type: 'string' },
    include: { type: 'string' },
    out: { type: 'string' },
  },
});

interface StageRecord {
  file: string;
  index: number;
  stage: string;
  value: unknown;
}

async function walk(root: string): Promise<string[]> {
  const found: string[] = [];
  const pending = [root];
  while (pending.length > 0) {
    const current = pending.pop()!;
    let entries;
    try {
      entries = await readdir(current, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const full = path.join(current, entry.name);
      if (entry.isDirectory()) pending.push(full);
      else if (entry.name.endsWith('.txt')) found.push(full);
    }
  }
  return found.sort();
}

function errorCode(error: unknown): { code: string } {
  const code = (error as { code?: unknown }).code;
  return { code: typeof code === 'string' ? code : 'UNKNOWN' };
}

function typescriptRecords(file: string, displayPath: string, bytes: Buffer): StageRecord[] {
  const records: StageRecord[] = [];
  const document = parseClausewitz(bytes, displayPath);
  const imported = importFocusTrees(document, {});
  records.push({
    file: displayPath,
    index: -1,
    stage: 'import-diagnostics',
    value: imported.diagnostics,
  });
  imported.plans.forEach((plan, index) => {
    records.push({ file: displayPath, index, stage: 'plan', value: plan });
    let layout;
    try {
      layout = layoutFocusTree(plan);
      records.push({ file: displayPath, index, stage: 'layout', value: layout });
    } catch (error) {
      records.push({ file: displayPath, index, stage: 'layout', value: { error: errorCode(error) } });
      return;
    }
    try {
      records.push({
        file: displayPath,
        index,
        stage: 'quality',
        value: evaluateFocusLayoutQuality(plan, layout.nodes).report,
      });
    } catch (error) {
      records.push({ file: displayPath, index, stage: 'quality', value: { error: errorCode(error) } });
    }
    try {
      records.push({
        file: displayPath,
        index,
        stage: 'lint',
        value: lintFocusTree(plan, { layout }),
      });
    } catch (error) {
      records.push({ file: displayPath, index, stage: 'lint', value: { error: errorCode(error) } });
    }
    try {
      records.push({
        file: displayPath,
        index,
        stage: 'compile',
        value: sha256Bytes(compileFocusTree(plan, layout)),
      });
    } catch (error) {
      records.push({ file: displayPath, index, stage: 'compile', value: { error: errorCode(error) } });
    }
  });
  void file;
  return records;
}

function firstDifference(left: unknown, right: unknown, at = ''): string | undefined {
  if (canonicalJson(left) === canonicalJson(right)) return undefined;
  if (
    typeof left === 'object' &&
    typeof right === 'object' &&
    left !== null &&
    right !== null &&
    Array.isArray(left) === Array.isArray(right)
  ) {
    const keys = new Set([...Object.keys(left), ...Object.keys(right)]);
    for (const key of [...keys].sort()) {
      const deeper = firstDifference(
        (left as Record<string, unknown>)[key],
        (right as Record<string, unknown>)[key],
        `${at}/${key}`,
      );
      if (deeper !== undefined) return deeper;
    }
  }
  return `${at}: ts=${canonicalJson(left)?.slice(0, 160)} rust=${canonicalJson(right)?.slice(0, 160)}`;
}

async function main(): Promise<number> {
  const dump = values.dump;
  const roots = values.dir ?? [];
  if (dump === undefined || roots.length === 0) {
    process.stderr.write('usage: focus-parity.ts --dump BIN --dir ROOT [--limit N]\n');
    return 2;
  }
  const include = values.include === undefined ? undefined : new RegExp(values.include, 'u');
  const limit = values.limit === undefined ? Infinity : Number(values.limit);
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'focus-parity-'));
  let differences = 0;
  let trees = 0;
  let files = 0;
  const report: string[] = [];
  const started = Date.now();
  let typescriptMs = 0;
  let rustMs = 0;
  try {
    for (const root of roots) {
      const all = (await walk(root)).filter((file) => {
        const rel = path.relative(root, file).replaceAll('\\', '/');
        return /common\/national_focus\//u.test(rel) && (include === undefined || include.test(rel));
      });
      for (const file of all.slice(0, limit)) {
        const display = path.relative(root, file).replaceAll('\\', '/');
        const bytes = await readFile(file);
        const t0 = Date.now();
        let expected: StageRecord[];
        try {
          expected = typescriptRecords(file, display, bytes);
        } catch (error) {
          report.push(`${display}: typescript threw ${String(error).slice(0, 200)}`);
          continue;
        }
        typescriptMs += Date.now() - t0;
        const listFile = path.join(temporary, 'in.json');
        await writeFile(listFile, JSON.stringify({ path: display, file }));
        const t1 = Date.now();
        const run = spawnSync(dump, [listFile], { encoding: 'utf8', maxBuffer: 1 << 30 });
        rustMs += Date.now() - t1;
        files += 1;
        if (run.status !== 0) {
          differences += 1;
          report.push(`${display}: rust dump failed (${run.status}) ${run.stderr.slice(0, 300)}`);
          continue;
        }
        const actual: StageRecord[] = run.stdout
          .split('\n')
          .filter((line) => line.length > 0)
          .map((line) => JSON.parse(line) as StageRecord);
        const byKey = new Map(actual.map((r) => [`${r.index}:${r.stage}`, r]));
        for (const record of expected) {
          if (record.stage === 'plan') trees += 1;
          const other = byKey.get(`${record.index}:${record.stage}`);
          const diff =
            other === undefined
              ? 'missing in rust output'
              : firstDifference(JSON.parse(canonicalJson(record.value)), other.value);
          if (diff !== undefined) {
            differences += 1;
            report.push(`${display} #${record.index} ${record.stage}: ${diff}`);
          }
        }
        if (actual.length !== expected.length) {
          differences += 1;
          report.push(`${display}: ${expected.length} ts records, ${actual.length} rust records`);
        }
      }
    }
  } finally {
    await rm(temporary, { recursive: true, force: true });
  }
  const summary = `files ${files}, trees ${trees}, differences ${differences}, typescript ${typescriptMs} ms, rust ${rustMs} ms (incl. process start), wall ${Date.now() - started} ms`;
  const text = [summary, ...report].join('\n');
  if (values.out !== undefined) await writeFile(values.out, `${text}\n`);
  process.stdout.write(`${text.split('\n').slice(0, 60).join('\n')}\n`);
  return differences === 0 ? 0 : 1;
}

process.exitCode = await main();
