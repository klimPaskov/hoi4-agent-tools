import { execFile } from 'node:child_process';
import { access, readFile } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { promisify } from 'node:util';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import type { SmokeResult } from '../../tests/helpers/mcp-stdio-smoke.js';

/**
 * The server a benchmark run drives. The default is this checkout's TypeScript server (Node, run
 * through tsx). `--server <command line>` runs the same suite against any other stdio MCP server,
 * such as the packaged Node release or the Rust `hoi4-agent-tools` binary. The server reads the
 * same `HOI4_AGENT_CONFIG` file and `HOI4_AGENT_TOOLS_PROFILES=all` as the Node server does.
 *
 * It adds to the smoke launcher what a head-to-head needs: start-up time (process start to the
 * `initialize` answer, and to the `tools/list` answer), memory of the whole process tree, and a
 * per-call timeout that is reported as a timeout and not as a wrong answer.
 */

const execFileAsync = promisify(execFile);
const projectRoot = path.resolve(import.meta.dirname, '..', '..');
const tsxCli = path.join(projectRoot, 'node_modules', 'tsx', 'dist', 'cli.mjs');
const stdioEntry = path.join(projectRoot, 'src', 'bin', 'stdio.ts');

export interface ServerSpec {
  /** Short name used in reports, for example `node` or `rust`. */
  label: string;
  command: string;
  args: string[];
  /** What the spec says in the report: the command line, without secrets. */
  description: string;
  env?: Record<string, string>;
}

/** The TypeScript server of this checkout, the way the CI smoke suites start it. */
export function sourceServerSpec(label = 'node'): ServerSpec {
  return {
    label,
    command: process.execPath,
    args: [tsxCli, stdioEntry],
    description: `node ${path.relative(projectRoot, stdioEntry)} (this checkout, through tsx)`,
  };
}

/** The compiled TypeScript server of this checkout (`npm run build`), as the npm package starts it. */
export function packageServerSpec(label = 'node'): ServerSpec {
  const entry = path.join(projectRoot, 'dist', 'bin', 'stdio.js');
  return {
    label,
    command: process.execPath,
    args: [entry],
    description: `node ${path.relative(projectRoot, entry)} (this checkout, compiled)`,
  };
}

/** Splits a command line on spaces; double and single quotes keep a part together. */
export function splitCommandLine(line: string): string[] {
  const parts: string[] = [];
  const pattern = /"([^"]*)"|'([^']*)'|(\S+)/gu;
  for (const match of line.matchAll(pattern)) parts.push(match[1] ?? match[2] ?? match[3] ?? '');
  return parts;
}

/**
 * `source` is this checkout's server through tsx, `package` its compiled build (no tsx start-up
 * cost, as an installed release runs). Anything else is a command line whose first word is the
 * program: `"C:/tools/hoi4-agent-tools.exe"`, or `node C:/path/dist/bin/stdio.js` for a package.
 */
export function parseServerSpec(label: string, text: string): ServerSpec {
  if (text === 'source') return sourceServerSpec(label);
  if (text === 'package') return packageServerSpec(label);
  const words = splitCommandLine(text);
  // Leading NAME=value words set environment variables for this server only, so two servers of one
  // run can use different engines: `HOI4_ENGINE=C:/x/hoi4-engine.exe node C:/x/dist/bin/stdio.js`.
  const env: Record<string, string> = {};
  while (words[0] !== undefined && /^[A-Za-z_][A-Za-z0-9_]*=/u.test(words[0])) {
    const [name, ...value] = words.shift()!.split('=');
    env[name!] = value.join('=');
  }
  const [command, ...args] = words;
  if (command === undefined || command === '') throw new Error(`--server ${label}: empty command`);
  return {
    label,
    command,
    args,
    description: text,
    ...(Object.keys(env).length > 0 ? { env } : {}),
  };
}

/** Why a spec cannot start, or undefined when its program exists (a bare name is looked up on PATH). */
export async function specUnavailable(spec: ServerSpec): Promise<string | undefined> {
  const program = /[\\/]/u.test(spec.command) ? spec.command : undefined;
  const entry = spec.command === process.execPath ? spec.args[0] : undefined;
  for (const file of [program, entry])
    if (file !== undefined && /[\\/]/u.test(file))
      try {
        await access(file);
      } catch {
        return `${file} does not exist${file.endsWith('stdio.js') ? ' (run npm run build)' : ''}`;
      }
  return undefined;
}

export interface MemorySample {
  /** Resident (working set) bytes of the whole process tree now. */
  currentBytes: number;
  /** The largest peak the operating system reports for the live processes of the tree, when it does. */
  peakBytes?: number;
  processes: number;
}

interface ProcessRow {
  pid: number;
  ppid: number;
  rssBytes: number;
  peakBytes?: number;
}

async function listProcesses(): Promise<ProcessRow[]> {
  if (process.platform === 'win32') {
    const { stdout } = await execFileAsync(
      'powershell.exe',
      [
        '-NoProfile',
        '-NonInteractive',
        '-Command',
        'Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,WorkingSetSize,PeakWorkingSetSize | Select-Object ProcessId,ParentProcessId,WorkingSetSize,PeakWorkingSetSize | ConvertTo-Json -Compress',
      ],
      { maxBuffer: 32 * 1024 * 1024, windowsHide: true },
    );
    const parsed = JSON.parse(stdout) as
      Array<Record<string, number | null>> | Record<string, number | null>;
    return (Array.isArray(parsed) ? parsed : [parsed]).map((row) => ({
      pid: Number(row.ProcessId),
      ppid: Number(row.ParentProcessId),
      rssBytes: Number(row.WorkingSetSize ?? 0),
      // Win32_Process reports the peak in kilobytes.
      peakBytes: Number(row.PeakWorkingSetSize ?? 0) * 1024,
    }));
  }
  const { stdout } = await execFileAsync('ps', ['-A', '-o', 'pid=,ppid=,rss='], {
    maxBuffer: 32 * 1024 * 1024,
  });
  const rows: ProcessRow[] = [];
  for (const line of stdout.split('\n')) {
    const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s*$/u.exec(line);
    if (match !== null)
      rows.push({
        pid: Number(match[1]),
        ppid: Number(match[2]),
        rssBytes: Number(match[3]) * 1024,
      });
  }
  if (process.platform === 'linux')
    await Promise.all(
      rows.map(async (row) => {
        try {
          const status = await readFile(`/proc/${row.pid}/status`, 'utf8');
          const peak = /^VmHWM:\s+(\d+) kB/mu.exec(status);
          if (peak !== null) row.peakBytes = Number(peak[1]) * 1024;
        } catch {
          /* the process ended */
        }
      }),
    );
  return rows;
}

/** Memory of `rootPid` and every process below it. */
export async function sampleProcessTree(rootPid: number): Promise<MemorySample> {
  const rows = await listProcesses();
  const children = new Map<number, ProcessRow[]>();
  for (const row of rows) children.set(row.ppid, [...(children.get(row.ppid) ?? []), row]);
  const tree: ProcessRow[] = [];
  const root = rows.find((row) => row.pid === rootPid);
  if (root === undefined) return { currentBytes: 0, processes: 0 };
  const queue = [root];
  const seen = new Set<number>();
  for (let row = queue.shift(); row !== undefined; row = queue.shift()) {
    if (seen.has(row.pid)) continue;
    seen.add(row.pid);
    tree.push(row);
    queue.push(...(children.get(row.pid) ?? []));
  }
  const peaks = tree.map(({ peakBytes }) => peakBytes ?? 0);
  return {
    currentBytes: tree.reduce((sum, row) => sum + row.rssBytes, 0),
    ...(peaks.some((peak) => peak > 0)
      ? { peakBytes: peaks.reduce((sum, peak) => sum + peak, 0) }
      : {}),
    processes: tree.length,
  };
}

export type CallFailureKind = 'timeout' | 'crash' | 'protocol';

export class CallFailure extends Error {
  constructor(
    readonly kind: CallFailureKind,
    message: string,
  ) {
    super(message);
  }
}

export interface BenchServer {
  spec: ServerSpec;
  client: Client;
  toolNames: string[];
  /** Milliseconds from starting the process to the `initialize` answer. */
  initializeMs: number;
  /** Milliseconds from starting the process to the `tools/list` answer. */
  toolsListMs: number;
  pid: number | null;
  /** True once the connection broke, so a caller restarts the server. */
  crashed(): boolean;
  call(tool: string, label: string, args: Record<string, unknown>): Promise<SmokeResult>;
  memory(): Promise<MemorySample | undefined>;
  stderr(): string;
  close(): Promise<void>;
}

/** Starting a server on a loaded machine can take far longer than the SDK default. */
const STARTUP_TIMEOUT_MS = 300_000;

export async function launchBenchServer(
  spec: ServerSpec,
  configPath: string,
  options: { callTimeoutMs: number },
): Promise<BenchServer> {
  const environment: Record<string, string> = {};
  for (const [key, value] of Object.entries(process.env))
    if (value !== undefined) environment[key] = value;
  Object.assign(environment, spec.env ?? {});
  environment.HOI4_AGENT_CONFIG = configPath;
  environment.HOI4_AGENT_TOOLS_PROFILES = 'all';
  const transport = new StdioClientTransport({
    command: spec.command,
    args: spec.args,
    cwd: projectRoot,
    env: environment,
    stderr: 'pipe',
  });
  const client = new Client({ name: 'bench', version: '1.0.0' });
  let stderrText = '';
  let closed = false;
  transport.stderr?.on('data', (chunk: Buffer) => {
    stderrText = `${stderrText}${chunk.toString('utf8')}`.slice(-20_000);
  });
  transport.onclose = () => {
    closed = true;
  };
  const started = performance.now();
  let initializeMs = 0;
  let toolsListMs = 0;
  let listed: Awaited<ReturnType<Client['listTools']>>;
  try {
    await client.connect(transport, { timeout: STARTUP_TIMEOUT_MS });
    initializeMs = Math.round(performance.now() - started);
    listed = await client.listTools(undefined, { timeout: STARTUP_TIMEOUT_MS });
    toolsListMs = Math.round(performance.now() - started);
  } catch (error) {
    await client.close().catch(() => undefined);
    throw new Error(
      `${spec.label} server failed to start: ${error instanceof Error ? error.message : String(error)}\n${stderrText.slice(-2_000)}`,
      { cause: error },
    );
  }
  const pid = transport.pid;
  return {
    spec,
    client,
    toolNames: listed.tools.map(({ name }) => name),
    initializeMs,
    toolsListMs,
    pid,
    crashed: () => closed,
    async call(tool, label, args) {
      const callStarted = performance.now();
      let raw: Awaited<ReturnType<Client['callTool']>>;
      try {
        raw = await client.callTool({ name: tool, arguments: args }, undefined, {
          timeout: options.callTimeoutMs,
          resetTimeoutOnProgress: false,
        });
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (closed || /connection closed|not connected/iu.test(message))
          throw new CallFailure('crash', `the server stopped during the call: ${message}`);
        if (/timed out|timeout/iu.test(message))
          throw new CallFailure('timeout', `no answer within ${options.callTimeoutMs} ms`);
        throw new CallFailure('protocol', message);
      }
      const milliseconds = Math.round(performance.now() - callStarted);
      const content = Array.isArray(raw.content) ? raw.content : [];
      let text = '';
      let imageBytes = 0;
      for (const item of content as Array<{ type: string; text?: string; data?: string }>) {
        if (item.type === 'text') text += item.text ?? '';
        else if (item.type === 'image') imageBytes += Buffer.byteLength(item.data ?? '', 'base64');
      }
      return {
        tool,
        label,
        isError: raw.isError === true,
        structured: (raw.structuredContent ?? {}) as SmokeResult['structured'],
        text,
        textBytes: Buffer.byteLength(text),
        structuredBytes: Buffer.byteLength(JSON.stringify(raw.structuredContent ?? {})),
        imageBytes,
        milliseconds,
      };
    },
    async memory() {
      if (pid === null || closed) return undefined;
      try {
        return await sampleProcessTree(pid);
      } catch {
        return undefined;
      }
    },
    stderr: () => stderrText,
    async close() {
      await client.close().catch(() => undefined);
    },
  };
}
