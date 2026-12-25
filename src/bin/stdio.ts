#!/usr/bin/env node
import { spawn } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { locateEngineBinary } from '../hoi4_agent_tools/core/engine-client.js';

/**
 * The `hoi4-agent-tools` command: starts the Rust server (`hoi4-engine mcp`) of this package with
 * the client's own pipes, on Windows, macOS and Linux. A client's configuration names this file or
 * the command, so an update changes nothing for its user.
 *
 * Where no engine binary runs (a platform without a bundled one, a checkout before its first
 * build, an older engine named by `HOI4_ENGINE`), the TypeScript server answers alone.
 */

const nodePart = path.join(
  path.dirname(fileURLToPath(import.meta.url)),
  `node-part${path.extname(fileURLToPath(import.meta.url))}`,
);

/** The exit code of an engine that does not know the `mcp` command; it has read no input then. */
const UNKNOWN_COMMAND = 2;

async function serveWithoutEngine(): Promise<void> {
  await import('./node-part.js');
}

async function serveWithEngine(engine: string): Promise<void> {
  const child = spawn(engine, ['mcp', ...process.argv.slice(2)], {
    stdio: 'inherit',
    windowsHide: true,
    env: {
      ...process.env,
      // How the server starts the TypeScript part: this Node with its options, and the entry.
      HOI4_AGENT_TOOLS_NODE_PART: JSON.stringify([process.execPath, ...process.execArgv, nodePart]),
      // The server ends when the client that started this process, or this process, is gone.
      HOI4_AGENT_TOOLS_PARENTS: [process.ppid, process.pid].join(','),
    },
  });
  const signals = ['SIGINT', 'SIGTERM', 'SIGHUP'] as const;
  const forward = (signal: NodeJS.Signals): void => {
    child.kill(signal);
  };
  for (const signal of signals) process.on(signal, forward);
  const ended = await new Promise<number | undefined>((resolve) => {
    child.once('error', () => resolve(undefined));
    child.once('exit', (code) => resolve(code ?? 1));
  });
  for (const signal of signals) process.off(signal, forward);
  if (ended === undefined || ended === UNKNOWN_COMMAND) await serveWithoutEngine();
  else process.exitCode = ended;
}

const engine = locateEngineBinary();
// A JavaScript engine is a test double that answers single operations, not a server.
if ('path' in engine && !/\.(?:c|m)?js$/iu.test(engine.path)) await serveWithEngine(engine.path);
else await serveWithoutEngine();
