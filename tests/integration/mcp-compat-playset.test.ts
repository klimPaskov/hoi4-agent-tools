import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, readdir, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';
import {
  compatModDataSchema,
  compatPlaysetDataSchema,
} from '../../src/hoi4_agent_tools/schemas/compat.js';

/**
 * hoi4.compat_check against a parent mod read in place by path (issues 348 and 350), on the real
 * `hoi4-engine`. The game is the engine's synthetic fixture game; the parent mod sits outside the
 * workspace list, like a Steam Workshop download, and must stay byte for byte unchanged.
 */

const GAME = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  '..',
  '..',
  'engine',
  'fixtures',
  'game',
);

const close: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const action of close.splice(0).reverse()) await action();
});

async function write(file: string, content: string): Promise<void> {
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, content);
}

/** Every file below `root` with its SHA-256, to show nothing was written. */
async function fingerprint(root: string): Promise<string[]> {
  const out: string[] = [];
  for (const entry of await readdir(root, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const file = path.join(entry.parentPath, entry.name);
    const hash = createHash('sha256')
      .update(await readFile(file))
      .digest('hex');
    out.push(`${path.relative(root, file).replaceAll('\\', '/')} ${hash}`);
  }
  return out.sort();
}

const SUBJECT_EVENT = `add_namespace = subject
country_event = {
\tid = subject.1
\timmediate = {
\t\tvanilla_effect = yes
\t}
\toption = {
\t\tname = subject.1.a
\t}
}
`;

async function setup() {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'hoi4-compat-ps-')));
  close.push(() => rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }));
  const subject = path.join(root, 'mods', 'subject');
  // Outside every configured root: a Workshop-style folder named by its item number.
  const parent = path.join(root, 'workshop', '1234567');
  await write(path.join(subject, 'descriptor.mod'), 'name="Subject"\n');
  await write(path.join(subject, 'events', 'subject.txt'), SUBJECT_EVENT);
  await write(path.join(subject, 'common', 'ideas', 'shared.txt'), 'ideas = { country = { } }\n');
  // The parent replaces the game's scripted effects with a file that lacks vanilla_effect.
  await write(
    path.join(parent, 'descriptor.mod'),
    'name="Parent"\nreplace_path="common/scripted_effects"\n',
  );
  await write(
    path.join(parent, 'common', 'scripted_effects', 'parent_effects.txt'),
    'parent_effect = {\n\tlog = "parent"\n}\n',
  );
  await write(path.join(parent, 'common', 'ideas', 'shared.txt'), 'ideas = { country = { } }\n');
  // A launcher .mod file beside the user folder's mod folder, naming the parent by absolute path.
  const modFile = path.join(root, 'user', 'mod', 'parent.mod');
  await write(modFile, `name="Parent"\npath="${parent.replaceAll('\\', '/')}"\n`);

  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [
        { id: 'subject', name: 'Subject', root: subject, gameRoot: GAME, includeGameDlc: false },
      ],
    }),
  );
  const server = createMcpServer(new CoreEngine(resolver));
  const mcp = new Client({ name: 'compat-playset-test', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await mcp.connect(clientTransport);
  close.push(async () => {
    await mcp.close();
    await server.close();
  });
  return {
    root,
    parent,
    modFile,
    call: (args: Record<string, unknown>) =>
      mcp.callTool({ name: 'hoi4.compat_check', arguments: { workspaceId: 'subject', ...args } }),
  };
}

interface Structured {
  code: string;
  validation: { passed: boolean };
  data: unknown;
}

describe('hoi4.compat_check with a parent mod read by path', () => {
  it('compares with an unregistered parent folder and reports the shared paths, writing nothing', async () => {
    const { parent, call } = await setup();
    const before = await fingerprint(parent);
    const result = await call({ mode: 'mod', other: parent });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    const structured = result.structuredContent as unknown as Structured;
    expect(structured.code).toBe('COMPAT_MOD_CHECKED');
    const data = compatModDataSchema.parse(structured.data);
    expect(data.other).toEqual({ id: 'path:1234567', name: 'Parent' });
    const parentFirst = data.loadOrders[0]!;
    expect(parentFirst.second.name).toBe('Subject');
    expect(parentFirst.sameFile.items).toEqual([
      { path: 'common/ideas/shared.txt', winner: 'Subject' },
    ]);
    expect(data.verdict).toBe('conflicts');
    expect(await fingerprint(parent)).toEqual(before);
  });

  it('accepts a launcher .mod file that names the parent folder', async () => {
    const { modFile, call } = await setup();
    const result = await call({ mode: 'mod', other: modFile });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    const data = compatModDataSchema.parse(
      (result.structuredContent as unknown as Structured).data,
    );
    expect(data.other.name).toBe('Parent');
  });

  it('reports a scripted effect call the parent removes, and nothing the game alone lacks', async () => {
    const { parent, call } = await setup();
    const before = await fingerprint(parent);
    const result = await call({ mode: 'playset', playset: [parent] });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    const structured = result.structuredContent as unknown as Structured;
    expect(structured.code).toBe('COMPAT_PLAYSET_CHECKED');
    expect(structured.validation.passed).toBe(false);
    const data = compatPlaysetDataSchema.parse(structured.data);
    expect(data.loadOrder.map(({ name }) => name)).toEqual(['Parent', 'Subject']);
    const effects = data.missing.find(({ kind }) => kind === 'scripted_effect');
    expect(effects).toMatchObject({ names: 1, uses: 1, missingAlone: 0 });
    expect(effects?.items).toEqual([
      { name: 'vanilla_effect', uses: 1, path: 'events/subject.txt', line: 5 },
    ]);
    expect(data.missingNames).toBe(1);
    expect(data.sameFile.items).toEqual([{ path: 'common/ideas/shared.txt', replaces: 'Parent' }]);
    expect(data.summary).not.toMatch(/\bcompatible\b/iu);
    expect(await fingerprint(parent)).toEqual(before);
  });

  it('refuses a folder that is not a mod, a missing path and a relative path', async () => {
    const { root, call } = await setup();
    await mkdir(path.join(root, 'empty'), { recursive: true });
    for (const [other, code] of [
      [path.join(root, 'empty'), 'COMPAT_OTHER_NOT_A_MOD'],
      [path.join(root, 'missing'), 'COMPAT_OTHER_PATH_MISSING'],
      ['user/mod/parent.mod', 'COMPAT_OTHER_PATH_INVALID'],
      [path.join(root, 'mods', 'subject', 'events'), 'COMPAT_OTHER_PATH_OVERLAP'],
      [path.join(root, 'mods', 'subject'), 'COMPAT_OTHER_IS_SELF'],
    ] as const) {
      const result = await call({ mode: 'mod', other });
      expect(result.isError, other).toBe(true);
      expect(JSON.stringify(result.structuredContent), other).toContain(code);
    }
  });
});
