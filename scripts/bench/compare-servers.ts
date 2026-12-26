import type { CaseResult, RunResult } from './runner.js';

/**
 * Head to head: the same cases run against two servers (the Node server and the Rust binary),
 * several runs each, then one row per tool with time (cold and warm p95), memory, correct answers
 * and failures, and a verdict (decision D-342: the Rust tool must be no slower and fail no more
 * often than Node on the same inputs).
 *
 * What the figures mean:
 * - **cold:** the first call of the tool on a freshly started server, in the fixed order the suite
 *   runs. A run starts a new server, so with several runs the p95 is taken over the runs.
 * - **warm:** repeated calls after one unmeasured call, pooled over the runs.
 * - **memory:** the resident size of the server's whole process tree right after the tool's last
 *   case. One server serves every tool, so this is the size it had grown to by then, not memory
 *   owned by the tool.
 * - **correct:** cases whose assertions all hold. A wrong answer is `failed`. No usable answer is an
 *   error: a timeout, a crash or a protocol error. A tool the server does not list is `not served`
 *   and is never counted as a failure.
 */

export interface ServerRuns {
  label: string;
  description: string;
  /** Why the server could not run at all (for example, no binary), when it did not. */
  unavailable?: string;
  runs: RunResult[];
}

export type SpeedVerdict = 'faster' | 'equal' | 'slower' | 'no data';
export type ReliabilityVerdict = 'better' | 'same' | 'worse' | 'no data';

export interface ToolFigures {
  served: boolean;
  /** Case executions, over all runs. */
  executions: number;
  passed: number;
  wrong: number;
  errors: number;
  timeouts: number;
  crashes: number;
  coldMs?: number;
  warmMs?: number;
  warmSamples: number;
  rssBytes?: number;
  /** The first failure text, for the report. */
  firstFailure?: string;
}

export interface ToolRow {
  tool: string;
  a: ToolFigures;
  b: ToolFigures;
  cold: SpeedVerdict;
  warm: SpeedVerdict;
  speed: SpeedVerdict | 'not served';
  reliability: ReliabilityVerdict | 'not served';
}

export function percentile(values: number[], fraction: number): number | undefined {
  if (values.length === 0) return undefined;
  const sorted = [...values].sort((left, right) => left - right);
  return sorted[Math.min(sorted.length - 1, Math.ceil(fraction * sorted.length) - 1)];
}

/** Warm p95 counts as different beyond 10 percent and 5 ms; cold beyond 20 percent and 25 ms. */
export function speedVerdict(
  reference: number | undefined,
  candidate: number | undefined,
  relative: number,
  absoluteMs: number,
): SpeedVerdict {
  if (reference === undefined || candidate === undefined) return 'no data';
  const margin = Math.max(reference * relative, absoluteMs);
  if (candidate > reference + margin) return 'slower';
  if (candidate < reference - margin) return 'faster';
  return 'equal';
}

function figures(runs: RunResult[], tool: string): ToolFigures {
  const cases: CaseResult[] = runs.flatMap((run) =>
    run.cases.filter((result) => result.tool === tool),
  );
  const served = cases.some((result) => result.notServed !== true);
  const ran = cases.filter(
    (result) => result.notServed !== true && result.outcome !== 'unavailable',
  );
  const colds: number[] = [];
  for (const run of runs) {
    const first = run.cases
      .filter(
        (result) =>
          result.tool === tool &&
          result.outcome !== 'unavailable' &&
          result.firstCallMs !== undefined,
      )
      .sort((left, right) => (left.seq ?? 0) - (right.seq ?? 0))[0];
    if (first?.firstCallMs !== undefined && first.outcome !== 'error')
      colds.push(first.firstCallMs);
  }
  const warm: number[] = [];
  for (const result of ran) {
    if (result.outcome === 'error') continue;
    // A cold case's first sample is the cold call itself.
    warm.push(...(result.timing === 'cold' ? result.milliseconds.slice(1) : result.milliseconds));
  }
  const rss = ran.map(({ rssBytes }) => rssBytes ?? 0).filter((bytes) => bytes > 0);
  const failing = ran.find(({ outcome }) => outcome !== 'passed');
  return {
    served,
    executions: ran.length,
    passed: ran.filter(({ outcome }) => outcome === 'passed').length,
    wrong: ran.filter(({ outcome }) => outcome === 'failed').length,
    errors: ran.filter(({ outcome }) => outcome === 'error').length,
    timeouts: ran.filter(({ errorKind }) => errorKind === 'timeout').length,
    crashes: ran.filter(({ errorKind }) => errorKind === 'crash').length,
    ...(colds.length === 0 ? {} : { coldMs: percentile(colds, 0.95)! }),
    ...(warm.length === 0 ? {} : { warmMs: percentile(warm, 0.95)! }),
    warmSamples: warm.length,
    ...(rss.length === 0 ? {} : { rssBytes: Math.max(...rss) }),
    ...(failing === undefined
      ? {}
      : { firstFailure: `${failing.id}: ${failing.failures[0] ?? failing.outcome}` }),
  };
}

export function compareServers(reference: ServerRuns, candidate: ServerRuns): ToolRow[] {
  const tools = [
    ...new Set(
      [...reference.runs, ...candidate.runs].flatMap((run) => run.cases.map(({ tool }) => tool)),
    ),
  ].sort();
  return tools.map((tool) => {
    const a = figures(reference.runs, tool);
    const b = figures(candidate.runs, tool);
    const cold = speedVerdict(a.coldMs, b.coldMs, 0.2, 25);
    const warm = speedVerdict(a.warmMs, b.warmMs, 0.1, 5);
    let speed: ToolRow['speed'];
    if (!b.served || candidate.unavailable !== undefined) speed = 'not served';
    else if (cold === 'slower' || warm === 'slower') speed = 'slower';
    else if (cold === 'no data' && warm === 'no data') speed = 'no data';
    else if (cold === 'faster' || warm === 'faster') speed = 'faster';
    else speed = 'equal';
    const failures = (figure: ToolFigures): number => figure.wrong + figure.errors;
    let reliability: ToolRow['reliability'];
    if (!b.served || candidate.unavailable !== undefined) reliability = 'not served';
    else if (a.executions === 0 || b.executions === 0) reliability = 'no data';
    else if (failures(b) / b.executions > failures(a) / a.executions) reliability = 'worse';
    else if (failures(b) / b.executions < failures(a) / a.executions) reliability = 'better';
    else reliability = 'same';
    return { tool, a, b, cold, warm, speed, reliability };
  });
}

const ms = (value: number | undefined): string => (value === undefined ? '-' : `${value}`);
const megabytes = (bytes: number | undefined): string =>
  bytes === undefined ? '-' : `${Math.round(bytes / 1024 ** 2)}`;
const cell = (text: string): string => text.replaceAll('|', '\\|').replaceAll('\n', ' ');

function summary(label: string, figure: ToolFigures, unavailable: string | undefined): string {
  if (unavailable !== undefined) return `${label}: not run (${unavailable})`;
  if (!figure.served) return `${label}: not served`;
  return `${label}: ${figure.passed}/${figure.executions} correct, ${figure.wrong} wrong, ${figure.errors} errors (${figure.timeouts} timeouts, ${figure.crashes} crashes)`;
}

function serverSection(server: ServerRuns): string[] {
  if (server.unavailable !== undefined)
    return [`- **${server.label}**: not run. ${server.unavailable}`];
  const figuresList = server.runs.flatMap((run) => (run.server === undefined ? [] : [run.server]));
  const median = (values: Array<number | undefined>): number | undefined =>
    percentile(
      values.filter((value): value is number => value !== undefined),
      0.5,
    );
  const max = (values: Array<number | undefined>): number | undefined => {
    const present = values.filter((value): value is number => value !== undefined);
    return present.length === 0 ? undefined : Math.max(...present);
  };
  const notServed = [...new Set(figuresList.flatMap((figure) => figure.notServed))];
  return [
    `- **${server.label}**: \`${server.description}\`. ${server.runs.length} run${server.runs.length === 1 ? '' : 's'}.`,
    `  - Start-up, median: \`initialize\` answered after ${ms(median(figuresList.map(({ initializeMs }) => initializeMs)))} ms, \`tools/list\` after ${ms(median(figuresList.map(({ toolsListMs }) => toolsListMs)))} ms; ${figuresList[0]?.toolCount ?? 0} tools listed.`,
    `  - Memory of the process tree: idle ${megabytes(median(figuresList.map(({ idleBytes }) => idleBytes)))} MB (median), largest between calls ${megabytes(max(figuresList.map(({ peakSampledBytes }) => peakSampledBytes)))} MB, largest peak the system reports ${megabytes(max(figuresList.map(({ peakReportedBytes }) => peakReportedBytes)))} MB.`,
    `  - Restarts after a crash: ${figuresList.reduce((sum, { restarts }) => sum + restarts, 0)}.`,
    ...(notServed.length === 0
      ? []
      : [
          `  - Not served (${notServed.length}): ${notServed.map((tool) => tool.replace('hoi4.', '')).join(', ')}.`,
        ]),
  ];
}

export function compareMarkdown(reference: ServerRuns, candidate: ServerRuns): string {
  const rows = compareServers(reference, candidate);
  const first = reference.runs[0] ?? candidate.runs[0];
  const count = (predicate: (row: ToolRow) => boolean): number => rows.filter(predicate).length;
  const lines = [
    `# ${reference.label} against ${candidate.label}`,
    '',
    ...(first === undefined
      ? []
      : [
          `Suite ${first.suite}, run ${first.startedAt} on ${first.platform}, ${first.machine.cpu}, ${first.machine.cores} cores, ${first.machine.memoryGb} GB.`,
          '',
        ]),
    '## Servers',
    '',
    ...serverSection(reference),
    ...serverSection(candidate),
    '',
    '## Verdict',
    '',
    `Reference ${reference.label}; candidate ${candidate.label}. ${rows.length} tools.`,
    '',
    `- Speed: ${count((row) => row.speed === 'faster')} faster, ${count((row) => row.speed === 'equal')} equal, ${count((row) => row.speed === 'slower')} slower, ${count((row) => row.speed === 'not served')} not served, ${count((row) => row.speed === 'no data')} no data.`,
    `- Reliability: ${count((row) => row.reliability === 'better')} better, ${count((row) => row.reliability === 'same')} same, ${count((row) => row.reliability === 'worse')} worse, ${count((row) => row.reliability === 'not served')} not served.`,
    '- Speed verdict: slower when the candidate is slower than the reference by more than 10 percent and 5 ms (warm p95) or 20 percent and 25 ms (cold); faster by the same margins the other way; equal otherwise.',
    '- Reliability verdict: compares the share of case executions that failed or errored.',
    '',
    '## Per tool',
    '',
    `| Tool | Cases | Cold p95 ms (${reference.label} / ${candidate.label}) | Warm p95 ms (${reference.label} / ${candidate.label}) | Memory MB after (${reference.label} / ${candidate.label}) | Correct (${reference.label} / ${candidate.label}) | Failures (${reference.label} / ${candidate.label}) | Speed | Reliability |`,
    '| --- | --- | --- | --- | --- | --- | --- | --- | --- |',
    ...rows.map((row) => {
      const correct = (figure: ToolFigures, unavailable: string | undefined): string =>
        unavailable !== undefined || !figure.served
          ? 'not served'
          : `${figure.passed}/${figure.executions}`;
      const failures = (figure: ToolFigures, unavailable: string | undefined): string =>
        unavailable !== undefined || !figure.served
          ? 'not served'
          : `${figure.wrong} wrong, ${figure.errors} err${figure.timeouts > 0 ? `, ${figure.timeouts} timeout` : ''}${figure.crashes > 0 ? `, ${figure.crashes} crash` : ''}`;
      const unserved = candidate.unavailable !== undefined || !row.b.served;
      return `| ${row.tool.replace('hoi4.', '')} | ${row.a.executions} | ${ms(row.a.coldMs)} / ${unserved ? 'not served' : ms(row.b.coldMs)} | ${ms(row.a.warmMs)} / ${unserved ? 'not served' : ms(row.b.warmMs)} | ${megabytes(row.a.rssBytes)} / ${unserved ? 'not served' : megabytes(row.b.rssBytes)} | ${correct(row.a, reference.unavailable)} / ${correct(row.b, candidate.unavailable)} | ${failures(row.a, reference.unavailable)} / ${failures(row.b, candidate.unavailable)} | ${row.speed} | ${row.reliability} |`;
    }),
    '',
    '## Failures and errors',
    '',
    ...rows.flatMap((row) =>
      [
        row.a.firstFailure === undefined
          ? []
          : [
              `- ${reference.label} ${summary(row.tool.replace('hoi4.', ''), row.a, reference.unavailable)}; first: ${cell(row.a.firstFailure.slice(0, 220))}`,
            ],
        row.b.firstFailure === undefined
          ? []
          : [
              `- ${candidate.label} ${summary(row.tool.replace('hoi4.', ''), row.b, candidate.unavailable)}; first: ${cell(row.b.firstFailure.slice(0, 220))}`,
            ],
      ].flat(),
    ),
  ];
  return `${lines.join('\n')}\n`;
}
