import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, rm, symlink, unlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import * as sourceScanner from '../../src/hoi4_agent_tools/core/scanner.js';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import {
  interfaceCreditsLines,
  INTERFACE_CREDITS_RULE,
} from '../../src/hoi4_agent_tools/package-check/credits-rule.js';
import { PackageAnalyzer } from '../../src/hoi4_agent_tools/package-check/service.js';
import { ScenarioAnalyzer } from '../../src/hoi4_agent_tools/scenario-suite/service.js';
import {
  packageCheckRequestSchema,
  scenarioTestRequestSchema,
} from '../../src/hoi4_agent_tools/schemas/scenarios.js';

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) await rm(root, { recursive: true, force: true });
});

function creditsText(lines: number): string {
  return Array.from({ length: lines }, (_, index) => `credit ${index + 1}`).join('\n') + '\n';
}

async function fixture(options: {
  gameLines?: number;
  modLines?: number;
  replacePath?: string;
  gameRoot?: boolean;
  dependencyLines?: number;
  dependencyReplacePath?: string;
  scanMaxFileBytes?: number;
}) {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-credits-'));
  roots.push(temporary);
  const mod = path.join(temporary, 'mod');
  const game = path.join(temporary, 'game');
  await mkdir(path.join(mod, 'interface'), { recursive: true });
  await mkdir(path.join(game, 'interface'), { recursive: true });
  if (options.gameLines !== undefined)
    await writeFile(path.join(game, 'interface', 'credits.txt'), creditsText(options.gameLines));
  if (options.modLines !== undefined)
    await writeFile(path.join(mod, 'interface', 'credits.txt'), creditsText(options.modLines));
  await writeFile(
    path.join(mod, 'descriptor.mod'),
    `name = "Credits"\n${options.replacePath === undefined ? '' : `replace_path="${options.replacePath}"\n`}`,
  );
  const dependency =
    options.dependencyLines !== undefined || options.dependencyReplacePath !== undefined
      ? path.join(temporary, 'dependency')
      : undefined;
  if (dependency !== undefined) {
    await mkdir(path.join(dependency, 'interface'), { recursive: true });
    await writeFile(
      path.join(dependency, 'descriptor.mod'),
      `name = "Credits dependency"\n${options.dependencyReplacePath === undefined ? '' : `replace_path="${options.dependencyReplacePath}"\n`}`,
    );
    if (options.dependencyLines !== undefined)
      await writeFile(
        path.join(dependency, 'interface', 'credits.txt'),
        creditsText(options.dependencyLines),
      );
  }
  const configuration = serverConfigurationSchema.parse({
    version: 1,
    serverStateRoot: path.join(temporary, 'state'),
    workspaces: [
      {
        id: 'mod',
        name: 'Credits mod',
        root: mod,
        ...(options.gameRoot === false ? {} : { gameRoot: game }),
        ...(dependency === undefined
          ? {}
          : { dependencies: [{ root: dependency, replacePaths: [] }] }),
        includeGameDlc: false,
      },
    ],
    ...(options.scanMaxFileBytes === undefined
      ? {}
      : { scanMaxFileBytes: options.scanMaxFileBytes }),
  });
  const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
  return { engine, mod, game };
}

async function packageCheck(engine: CoreEngine, expectedRevision?: string) {
  return new PackageAnalyzer(engine).check(
    packageCheckRequestSchema.parse({
      workspaceId: 'mod',
      manifest: { schemaVersion: '1.0', id: 'credits' },
      ...(expectedRevision === undefined ? {} : { expectedRevision }),
    }),
  );
}

describe('hoi4.package_check interface/credits.txt rule', () => {
  it('counts lines without treating a final newline as an extra line', () => {
    expect(interfaceCreditsLines(Buffer.from(''))).toBe(0);
    expect(interfaceCreditsLines(Buffer.from('one\n'))).toBe(1);
    expect(interfaceCreditsLines(Buffer.from('one\ntwo'))).toBe(2);
    expect(interfaceCreditsLines(Buffer.from('one\r\ntwo\r\n'))).toBe(2);
    expect(interfaceCreditsLines(Buffer.from('\uFEFFone\ntwo\n'))).toBe(2);
  });

  it('records the game build and observed limit as the rule evidence', () => {
    expect(INTERFACE_CREDITS_RULE.evidence).toMatchObject({
      gameBuild: '1.19.4.2',
      platform: 'Linux',
      observedLimitLines: 90,
    });
    expect(INTERFACE_CREDITS_RULE.suggestion).toContain("game's line count");
  });

  it('reports an overridden credits.txt shorter than the installed game file', async () => {
    const { engine } = await fixture({ gameLines: 95, modLines: 12 });
    const result = await packageCheck(engine);
    expect(result.code).toBe('PACKAGE_CHECK_INCOMPLETE');
    expect(result.data).toMatchObject({
      complete: false,
      items: 1,
      present: 0,
      absent: 1,
      unresolved: 0,
      notPresent: [
        {
          category: 'rule',
          id: 'interface-credits-too-short:interface/credits.txt',
          status: 'absent',
          path: 'interface/credits.txt',
        },
      ],
    });
    expect(result.data.notPresent[0]?.reason).toContain("12 of the game's 95 lines");
    expect(result.diagnostics).toEqual([
      expect.objectContaining({
        code: 'PACKAGE_CREDITS_TOO_SHORT',
        severity: 'error',
        category: 'validation',
        details: expect.objectContaining({
          rule: 'interface-credits-too-short',
          lines: 12,
          threshold: 95,
          gameBuild: '1.19.4.2',
          observedLimitLines: 90,
        }),
      }),
    ]);
    expect(result.diagnostics[0]?.message).toContain('12 lines');
    expect(result.diagnostics[0]?.message).toContain('95 lines');
    expect(result.diagnostics[0]?.message).toContain(
      "Keep the game's line count or do not override interface/credits.txt.",
    );
    expect(result.validation.passed).toBe(false);
    expect(result.validation.checks).toContainEqual(
      expect.objectContaining({ id: 'interface-credits-too-short', passed: false }),
    );
  });

  it('derives the threshold from the installed game file instead of a fixed number', async () => {
    const { engine } = await fixture({ gameLines: 5, modLines: 4 });
    const result = await packageCheck(engine);
    expect(result.code).toBe('PACKAGE_CHECK_INCOMPLETE');
    expect(result.diagnostics[0]?.details).toMatchObject({ lines: 4, threshold: 5 });
    expect(result.diagnostics[0]?.message).toContain('4 lines');
    expect(result.diagnostics[0]?.message).toContain('5 lines');
  });

  it('accepts an override with at least the game file line count', async () => {
    const equal = await packageCheck((await fixture({ gameLines: 95, modLines: 95 })).engine);
    expect(equal.code).toBe('PACKAGE_CHECK_PASSED');
    expect(equal.data).toMatchObject({ complete: true, items: 0, absent: 0, notPresent: [] });
    expect(equal.diagnostics).toEqual([]);
    expect(equal.validation.checks).toEqual([
      expect.objectContaining({ id: 'package-connections', passed: true }),
    ]);
    const longer = await packageCheck((await fixture({ gameLines: 95, modLines: 120 })).engine);
    expect(longer.code).toBe('PACKAGE_CHECK_PASSED');
  });

  it('reports a replace_path covering interface that leaves no credits file loaded', async () => {
    const { engine } = await fixture({ gameLines: 95, replacePath: 'interface' });
    const result = await packageCheck(engine);
    expect(result.code).toBe('PACKAGE_CHECK_INCOMPLETE');
    expect(result.data).toMatchObject({ complete: false, absent: 1 });
    expect(result.data.notPresent[0]?.reason).toContain('replace_path covering interface');
    expect(result.data.notPresent[0]?.reason).toContain("0 of the game's 95 lines");
    expect(result.diagnostics[0]?.details).toMatchObject({ lines: 0, threshold: 95 });
  });

  it('accepts a replace_path over interface when the mod supplies a long enough credits.txt', async () => {
    const { engine } = await fixture({ gameLines: 95, modLines: 95, replacePath: 'interface/' });
    const result = await packageCheck(engine);
    expect(result.code).toBe('PACKAGE_CHECK_PASSED');
    expect(result.diagnostics).toEqual([]);
  });

  it('ignores replace_path on another folder and mods that do not override credits.txt', async () => {
    const otherFolder = await packageCheck(
      (await fixture({ gameLines: 95, replacePath: 'common/ideas' })).engine,
    );
    expect(otherFolder.code).toBe('PACKAGE_CHECK_PASSED');
    const noOverride = await packageCheck((await fixture({ gameLines: 95 })).engine);
    expect(noOverride.code).toBe('PACKAGE_CHECK_PASSED');
  });

  it('does not flag a short override when no installed game file gives the threshold', async () => {
    const { engine } = await fixture({ modLines: 3, gameRoot: false });
    const result = await packageCheck(engine);
    expect(result.code).toBe('PACKAGE_CHECK_PASSED');
    expect(result.data).toMatchObject({ complete: true, items: 0 });
  });

  it('binds the source revision and provenance to the credits files', async () => {
    const { engine, mod } = await fixture({ gameLines: 95, modLines: 95 });
    const first = await packageCheck(engine);
    expect(first.code).toBe('PACKAGE_CHECK_PASSED');
    const sourceRevision = first.data.sourceRevision;
    expect(sourceRevision).toMatch(/^[a-f0-9]{64}$/u);
    const artifact = await engine.artifacts.describe(
      engine.resolver.get('mod'),
      first.artifacts[0]!.uri,
    );
    expect(artifact.provenance.sourceHashes).toMatchObject({
      'before:mod:interface/credits.txt': sha256Bytes(Buffer.from(creditsText(95))),
      'before:game:interface/credits.txt': sha256Bytes(Buffer.from(creditsText(95))),
    });
    expect(artifact.provenance.metadata?.sourceInventory).toMatchObject({
      count: expect.any(Number),
      digest: expect.stringMatching(/^[a-f0-9]{64}$/u),
    });
    await writeFile(
      path.join(mod, 'interface', 'credits.txt'),
      creditsText(95).replace('credit 1\n', 'credit one\n'),
    );
    await expect(packageCheck(engine, sourceRevision)).rejects.toMatchObject({
      code: 'PACKAGE_SOURCE_STALE',
    });
    const second = await packageCheck(engine);
    expect(second.code).toBe('PACKAGE_CHECK_PASSED');
    expect(second.data.sourceRevision).not.toBe(sourceRevision);
  });

  it('reports a short credits.txt supplied by a dependency layer', async () => {
    const { engine } = await fixture({ gameLines: 95, dependencyLines: 12 });
    const result = await packageCheck(engine);
    expect(result.code).toBe('PACKAGE_CHECK_INCOMPLETE');
    expect(result.diagnostics[0]?.details).toMatchObject({ lines: 12, threshold: 95 });
    expect(result.data.notPresent[0]?.reason).toContain("12 of the game's 95 lines");
  });

  it('reports a dependency replace_path covering interface without a replacement', async () => {
    const { engine } = await fixture({ gameLines: 95, dependencyReplacePath: 'interface' });
    const result = await packageCheck(engine);
    expect(result.code).toBe('PACKAGE_CHECK_INCOMPLETE');
    expect(result.data.notPresent[0]?.reason).toContain('replace_path covering interface');
    expect(result.diagnostics[0]?.details).toMatchObject({ lines: 0, threshold: 95 });
  });

  it('rejects an oversized credits override through the bounded scan reader', async () => {
    const { engine } = await fixture({
      gameLines: 95,
      modLines: 10_000,
      scanMaxFileBytes: 65_536,
    });
    await expect(packageCheck(engine)).rejects.toMatchObject({ code: 'SCAN_BYTE_LIMIT' });
  });

  it('rejects a game credits path swapped to an outside symlink before direct read', async () => {
    const { engine, game } = await fixture({ gameLines: 95, replacePath: 'interface' });
    const gameCredits = path.join(game, 'interface', 'credits.txt');
    const outside = path.join(path.dirname(game), 'outside-credits.txt');
    await writeFile(outside, creditsText(95));
    let gameCreditsPrepares = 0;
    const originalPrepare = sourceScanner.prepareSource;
    const spy = vi
      .spyOn(sourceScanner, 'prepareSource')
      .mockImplementation(async (root, relativePath, signal) => {
        if (
          (root as { kind?: string }).kind === 'game' &&
          relativePath === 'interface/credits.txt'
        ) {
          gameCreditsPrepares += 1;
          if (gameCreditsPrepares === 1) {
            await unlink(gameCredits);
            await symlink(outside, gameCredits);
          }
        }
        return originalPrepare(root, relativePath, signal);
      });
    try {
      await expect(packageCheck(engine)).rejects.toMatchObject({ code: 'SCAN_ROOT_ESCAPE' });
    } finally {
      spy.mockRestore();
    }
  });

  it.skipIf(process.platform === 'win32')(
    'does not block on a game credits FIFO with no writer',
    async () => {
      const { engine, game } = await fixture({ gameLines: 95, replacePath: 'interface' });
      const gameCredits = path.join(game, 'interface', 'credits.txt');
      await unlink(gameCredits);
      execFileSync('mkfifo', [gameCredits]);
      const result = await Promise.race([
        packageCheck(engine),
        new Promise<never>((_, reject) =>
          setTimeout(() => reject(new Error('package check blocked on FIFO')), 3000),
        ),
      ]);
      expect(result.code).toBe('PACKAGE_CHECK_PASSED');
    },
  );

  it('ignores an in-root symlinked game credits baseline like the scanner does', async () => {
    const { engine, game } = await fixture({ gameLines: 95 });
    const gameCredits = path.join(game, 'interface', 'credits.txt');
    const target = path.join(game, 'interface', 'real-credits.txt');
    await writeFile(target, creditsText(95));
    await unlink(gameCredits);
    await symlink(target, gameCredits);
    const result = await packageCheck(engine);
    expect(result.code).toBe('PACKAGE_CHECK_PASSED');
    expect(result.data).toMatchObject({ complete: true, items: 0 });
  });

  it.skipIf(process.platform === 'win32')(
    'rejects a game credits path swapped to a FIFO before direct read without blocking',
    async () => {
      const { engine, game } = await fixture({ gameLines: 95 });
      const gameCredits = path.join(game, 'interface', 'credits.txt');
      let gameCreditsPrepares = 0;
      const originalPrepare = sourceScanner.prepareSource;
      const spy = vi
        .spyOn(sourceScanner, 'prepareSource')
        .mockImplementation(async (root, relativePath, signal) => {
          if (
            (root as { kind?: string }).kind === 'game' &&
            relativePath === 'interface/credits.txt'
          ) {
            gameCreditsPrepares += 1;
            if (gameCreditsPrepares === 1) {
              await unlink(gameCredits);
              execFileSync('mkfifo', [gameCredits]);
            }
          }
          return originalPrepare(root, relativePath, signal);
        });
      try {
        await expect(
          Promise.race([
            packageCheck(engine),
            new Promise<never>((_, reject) =>
              setTimeout(() => reject(new Error('package check blocked on FIFO swap')), 3000),
            ),
          ]),
        ).rejects.toMatchObject({ code: 'SCAN_SOURCE_CHANGED' });
      } finally {
        spy.mockRestore();
      }
    },
  );

  it('runs package cases with the credits-aware suite revision and pins continuations to it', async () => {
    const { engine, mod } = await fixture({ gameLines: 95, modLines: 95 });
    const suite = {
      schemaVersion: '1.0',
      id: 'credits-suite',
      cases: [
        {
          id: 'credits_first',
          domain: 'package',
          manifest: { schemaVersion: '1.0', id: 'credits' },
        },
        {
          id: 'credits_second',
          domain: 'package',
          manifest: { schemaVersion: '1.0', id: 'credits-again' },
        },
      ],
    };
    const analyzer = new ScenarioAnalyzer(engine);
    const first = await analyzer.test(
      scenarioTestRequestSchema.parse({ workspaceId: 'mod', suite, maxCases: 1 }),
    );
    const direct = await packageCheck(engine);
    expect(first.data).toMatchObject({ start: 0, end: 1, pending: 1, failed: 0, unresolved: 0 });
    expect(first.data.sourceRevision).toBe(direct.data.sourceRevision);
    expect(first.data.continuation).toBeDefined();
    await writeFile(
      path.join(mod, 'interface', 'credits.txt'),
      creditsText(95).replace('credit 1\n', 'credit one\n'),
    );
    await expect(
      analyzer.test(
        scenarioTestRequestSchema.parse({
          workspaceId: 'mod',
          suite,
          maxCases: 1,
          continuation: first.data.continuation,
          refresh: true,
        }),
      ),
    ).rejects.toMatchObject({ code: 'SCENARIO_CONTINUATION_STALE' });
  });
});
