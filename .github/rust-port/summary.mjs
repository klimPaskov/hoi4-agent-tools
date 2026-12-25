// Turns the logs of night.sh into one comment: node summary.mjs <out folder> <branch> <sha>
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';

const [out, branch, sha] = process.argv.slice(2);
const LIMIT = 60_000;
const read = (name) => {
  const file = path.join(out, name);
  return existsSync(file) ? readFileSync(file, 'utf8').replace(/\u001b\[[0-9;]*m/gu, '') : '';
};
const unique = (list) => [...new Set(list)];
const parts = [];
const section = (title, lines, most) => {
  if (lines.length === 0) return;
  const shown = lines.slice(0, most).map((line) => line.slice(0, 260));
  const more = lines.length > most ? `\n... ${lines.length - most} more, see the artifact` : '';
  parts.push(
    `<details><summary>${title}: ${lines.length}</summary>\n\n\`\`\`text\n${shown.join('\n').replaceAll('```', "'''")}${more}\n\`\`\`\n</details>\n`,
  );
};

const steps = read('steps.tsv')
  .split('\n')
  .filter(Boolean)
  .map((line) => line.split('\t'));
const word = (code) =>
  code === '0' ? 'ok' : code === '124' || code === '137' ? 'time over' : 'failed';

// Rust: "error[E0308]: text" is followed by "  --> file:line".
const compilerErrors = (text) => {
  const lines = text.split('\n');
  const found = [];
  for (const [index, line] of lines.entries()) {
    if (
      !/^(error|warning: unused)(\[|:)/u.test(line) ||
      /could not compile|aborting due/u.test(line)
    )
      continue;
    const place = lines.slice(index + 1, index + 6).find((entry) => /^\s*-->/u.test(entry));
    found.push(`${place?.replace(/^\s*-->\s*/u, '') ?? '?'}  ${line}`);
  }
  return unique(found);
};
section('Build errors', compilerErrors(read('build.txt')), 80);
section('Clippy errors', compilerErrors(read('clippy.txt')), 60);
section(
  'Rust tests that failed',
  unique([
    ...compilerErrors(read('rust-tests.txt')),
    ...read('rust-tests.txt')
      .split('\n')
      .filter((line) => /^test .* FAILED$|panicked at|^\s*(left|right): /u.test(line)),
  ]),
  80,
);
section(
  'Type errors',
  read('types.txt')
    .split('\n')
    .filter((line) => /error TS\d+/u.test(line)),
  50,
);
section(
  'Lint',
  read('lint.txt')
    .split('\n')
    .filter((line) => /^\/|\serror\s/u.test(line)),
  50,
);

const parityText = ['parity.txt', 'parity-script.txt', 'tool-tests.txt'].map(read).join('\n');
const parity = unique(
  parityText
    .split('\n')
    .filter((line) => line.includes('PARITY'))
    .map((line) => line.trim()),
);
const equal = parity.filter((line) => /\bequal\b|\b0 differ/u.test(line));
const different = parity.filter((line) => !equal.includes(line));
section('Comparison: cases that are equal', equal, 40);
section('Comparison: cases that differ, are refused or not built', different, 150);
section(
  'Output of the comparison (end)',
  ['parity.txt', 'parity-script.txt']
    .flatMap((name) => read(name).trimEnd().split('\n').slice(-60))
    .filter(Boolean),
  120,
);
section(
  'Tool tests that failed',
  unique(
    read('tool-tests.txt')
      .split('\n')
      .filter((line) => /^\s*(FAIL|Error:|AssertionError)|Tests .*failed/u.test(line))
      .map((line) => line.trim()),
  ),
  80,
);

// The whole answers of the same benchmark calls, main against the branch.
const VOLATILE =
  /(ms|milliseconds|duration|elapsed|time|at|timestamp|version|sha256|revision|uri|jobId|taskId|size)$/iu;
const clean = (value) =>
  typeof value === 'string'
    ? value
        .replace(/[^\s"']*hoi4-bench-[A-Za-z0-9]+-[A-Za-z0-9]+/gu, '<folder>')
        .replace(/[a-f0-9]{64}/gu, '<hash>')
        .replace(/\b\d+(\.\d+)? ?ms\b/gu, '<time>')
    : value;
const compareValues = (left, right, where, found) => {
  if (found.length >= 2000) return;
  if (Array.isArray(left) && Array.isArray(right)) {
    if (left.length !== right.length)
      found.push(`${where}: ${left.length} entries, ${right.length} entries`);
    for (let index = 0; index < Math.min(left.length, right.length); index++)
      compareValues(left[index], right[index], `${where}[${index}]`, found);
    return;
  }
  if (left && right && typeof left === 'object' && typeof right === 'object') {
    for (const key of unique([...Object.keys(left), ...Object.keys(right)])) {
      if (VOLATILE.test(key) && typeof left[key] !== 'object') continue;
      compareValues(left[key], right[key], `${where}.${key}`, found);
    }
    return;
  }
  const [a, b] = [clean(left), clean(right)];
  if (a !== b) found.push(`${where}: ${JSON.stringify(a)} | ${JSON.stringify(b)}`);
};
for (const size of ['small', 'large']) {
  const main = path.join(out, size, 'calls', '0', '0');
  const mine = path.join(out, size, 'calls', '1', '0');
  if (!existsSync(main) || !existsSync(mine)) continue;
  const lines = [];
  let same = 0;
  for (const name of unique([...readdirSync(main), ...readdirSync(mine)]).sort()) {
    const files = [path.join(main, name), path.join(mine, name)];
    if (!files.every((file) => existsSync(file))) {
      lines.push(`${name}: answered by ${existsSync(files[0]) ? 'main' : 'the branch'} only`);
      continue;
    }
    const [left, right] = files.map((file) => JSON.parse(readFileSync(file, 'utf8')));
    const found = [];
    compareValues(left.structured, right.structured, '', found);
    if (found.length === 0) same++;
    else
      lines.push(
        `${name}: ${found.length} differences`,
        ...found.slice(0, 8).map((line) => `    ${line}`),
      );
  }
  parts.push(`Benchmark calls (${size} mod) with the same whole answer: ${same}.\n`);
  section(`Benchmark calls (${size} mod) with another answer`, lines, 150);
}

// Time and memory: one row per tool, with how many times faster the branch is.
for (const size of ['small', 'large']) {
  const file = path.join(out, size, 'runs.json');
  if (!existsSync(file)) continue;
  const [main, mine] = JSON.parse(readFileSync(file, 'utf8'));
  const middle = (list) => [...list].sort((a, b) => a - b)[Math.floor(list.length / 2)];
  const figures = (server) => {
    const tools = new Map();
    for (const run of server.runs)
      for (const result of run.cases) {
        const entry = tools.get(result.tool) ?? {
          first: [],
          same: [],
          again: [],
          memory: [],
          bad: [],
        };
        tools.set(result.tool, entry);
        if (result.outcome === 'error' || result.outcome === 'unavailable') {
          entry.bad.push(result.errorKind ?? result.outcome);
          continue;
        }
        if (result.firstCallMs !== undefined) entry.first.push(result.firstCallMs);
        if (result.unchangedMs !== undefined) entry.same.push(result.unchangedMs);
        entry.again.push(...result.milliseconds);
        if (result.rssBytes !== undefined) entry.memory.push(result.rssBytes / 1024 ** 2);
      }
    return tools;
  };
  const [a, b] = [figures(main), figures(mine)];
  const cell = (left, right, unit) => {
    if (left === undefined || right === undefined) return `${left ?? '-'} / ${right ?? '-'}`;
    const ratio = right === 0 ? '' : ` (${(left / right).toFixed(1)}x)`;
    return `${Math.round(left)} / ${Math.round(right)}${unit}${ratio}`;
  };
  const rows = unique([...a.keys(), ...b.keys()])
    .sort()
    .map((tool) => {
      const [left, right] = [a.get(tool), b.get(tool)];
      const max = (list) =>
        list === undefined || list.length === 0 ? undefined : Math.max(...list);
      return `| ${tool.replace('hoi4.', '')} | ${cell(max(left?.first), max(right?.first), ' ms')} | ${cell(middle(left?.same ?? []), middle(right?.same ?? []), ' ms')} | ${cell(middle(left?.again ?? []), middle(right?.again ?? []), ' ms')} | ${cell(max(left?.memory), max(right?.memory), ' MB')} | ${unique([...(left?.bad ?? []).map((kind) => `main ${kind}`), ...(right?.bad ?? []).map((kind) => `branch ${kind}`)]).join(', ')} |`;
    });
  const start = (server, key) =>
    middle(server.runs.map((run) => run.server?.[key]).filter((value) => value !== undefined));
  parts.push(
    `**Time and memory, ${size} mod${size === 'large' ? ' (about 40,000 files)' : ''}**, main / branch (times faster)\n\n` +
      `| Tool | First call, slowest case | Repeated, nothing changed | Repeated${size === 'large' ? ' after one changed file' : ''} | Memory after | No answer |\n| --- | --- | --- | --- | --- | --- |\n${rows.join('\n')}\n\n` +
      `Start: handshake ${cell(start(main, 'initializeMs'), start(mine, 'initializeMs'), ' ms')}, tool list ${cell(start(main, 'toolsListMs'), start(mine, 'toolsListMs'), ' ms')}, idle memory ${cell((start(main, 'idleBytes') ?? 0) / 1024 ** 2, (start(mine, 'idleBytes') ?? 0) / 1024 ** 2, ' MB')}.\n${[main, mine].map((server) => (server.unavailable ? `\n${server.label} did not run: ${server.unavailable}` : '')).join('')}`,
  );
}

const compared = steps.some(([name]) => name.startsWith('compare'));
const head = [
  `### Long check of \`${branch}\` at ${sha.slice(0, 8)}`,
  '',
  `| Step | Result | Seconds |\n| --- | --- | --- |\n${steps.map(([name, code, seconds]) => `| ${name} | ${word(code)} | ${seconds} |`).join('\n')}`,
  '',
  `Comparison cases: ${equal.length} equal, ${different.length} not.${compared ? '' : ' The engine did not build, so nothing was compared or measured.'}`,
  branch.endsWith('writers')
    ? 'The writers of this branch still run the TypeScript path beside the engine, so their times are not a measurement.'
    : '',
  'All logs, every answer and `repairs.patch` (format, lint suggestions, lock file: `git apply repairs.patch`) are in the artifact `night` of the run.',
  '',
].join('\n');
let body = head;
// The figures first, then the lists, as far as a comment holds them.
const ordered = [
  ...parts.filter((part) => part.startsWith('**Time')),
  ...parts.filter((part) => !part.startsWith('**Time')),
];
for (const part of ordered) {
  if (body.length + part.length > LIMIT) {
    body += '\nMore in the artifact.\n';
    break;
  }
  body += `\n${part}`;
}
writeFileSync(path.join(out, 'comment.md'), body);
