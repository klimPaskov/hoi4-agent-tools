import { access, copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import os from 'node:os';
import path from 'node:path';
import sharp from 'sharp';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { focusDomainScanPatterns } from '../src/hoi4_agent_tools/core/domain-scan-patterns.js';
import { CoreEngine } from '../src/hoi4_agent_tools/core/engine.js';
import { parseClausewitz } from '../src/hoi4_agent_tools/core/source/index.js';
import { WorkspaceResolver } from '../src/hoi4_agent_tools/core/workspace.js';
import { FocusWorkbench, importFocusTrees } from '../src/hoi4_agent_tools/focus/index.js';
import { renderFocusGameView } from '../src/hoi4_agent_tools/focus/game-render.js';
import { RENDER_MAX_PIXELS } from '../src/hoi4_agent_tools/core/render-budget.js';
import { TechnologyTreeViewer } from '../src/hoi4_agent_tools/technology/index.js';

const projectRoot = path.resolve(import.meta.dirname, '..');
const outputRoot = path.join(projectRoot, 'docs', 'images', 'comparisons');
const gameRoot = process.env.HOI4_GAME_ROOT;
const modRoot = process.env.HOI4_EXTERNAL_MOD_ROOT;
if (gameRoot === undefined || modRoot === undefined)
  throw new Error('Set HOI4_GAME_ROOT and HOI4_EXTERNAL_MOD_ROOT');
await Promise.all([access(gameRoot), access(modRoot)]);

const references = [
  ['HOI4_FURY_SCREENSHOT', 'fury-ingame.png'],
  ['HOI4_HOLY_REALM_SCREENSHOT', 'holy-realm-ingame.png'],
  ['HOI4_UTOPIA_SCREENSHOT', 'utopia-ingame.png'],
  ['HOI4_INFANTRY_SCREENSHOT', 'infantry-ingame.png'],
  ['HOI4_CHEMICAL_CURRENT_SCREENSHOT', 'chemical-recent-ingame.png'],
] as const;

const focusTrees = [
  ['common/national_focus/007_fury_focus_tree.txt', 'fury_focus_tree', 'fury-mcp.png'],
  ['common/national_focus/003_holy_realm.txt', 'THR_focus', 'holy-realm-mcp.png'],
  [
    'common/national_focus/015_utopia_manifesto_focus_tree.txt',
    'utopia_manifesto_tree',
    'utopia-mcp.png',
  ],
] as const;
const technologyFolders = [['infantry_folder', 'infantry-mcp.png']] as const;
const historicalChemicalRevision = '4efc01fc87f1137e98c864f928dd5603e6b7d2f1';
const historicalChemicalSources = [
  'common/technologies/chaosx_technologies.txt',
  'interface/countrytechtreeview.gui',
] as const;
const comparisonStage = process.env.HOI4_COMPARISON_STAGE ?? 'all';
if (!['all', 'current', 'historical', 'focus'].includes(comparisonStage))
  throw new Error('HOI4_COMPARISON_STAGE must be all, current, historical, or focus');
const historicalOnly = comparisonStage === 'historical';
const focusOnly = comparisonStage === 'focus';
const currentOnly = comparisonStage === 'current' || focusOnly;

const temporaryRoot = await mkdtemp(path.join(os.tmpdir(), 'hoi4-real-visual-comparisons-'));
try {
  await mkdir(outputRoot, { recursive: true });
  const priorManifest =
    comparisonStage !== 'all'
      ? (JSON.parse(await readFile(path.join(outputRoot, 'manifest.json'), 'utf8')) as {
          focusSourceRevision: string;
          focus: unknown[];
          technology: unknown[];
          historicalChemical: unknown;
        })
      : undefined;
  let focusSourceRevision = priorManifest?.focusSourceRevision;
  const focusManifest: unknown[] = historicalOnly ? (priorManifest?.focus ?? []) : [];
  const technologyManifest: unknown[] =
    historicalOnly || focusOnly ? (priorManifest?.technology ?? []) : [];
  if (!historicalOnly) {
    for (const [variable, filename] of references) {
      const source = process.env[variable];
      const destination = path.join(outputRoot, filename);
      if (source === undefined) {
        await access(destination);
        continue;
      }
      await access(source);
      await copyFile(source, destination);
    }
    const configuration = serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(temporaryRoot, 'state'),
      storageRoots: [path.join(temporaryRoot, 'artifacts'), path.join(temporaryRoot, 'cache')],
      workspaces: [
        {
          id: 'real-visual-comparisons',
          name: 'User-approved game comparison',
          root: modRoot,
          gameRoot,
          kind: 'mod',
          artifactRoot: path.join(temporaryRoot, 'artifacts'),
          cacheRoot: path.join(temporaryRoot, 'cache'),
        },
      ],
    });
    const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
    await engine.initialize();
    const workspaceId = 'real-visual-comparisons';
    const workspace = engine.resolver.get(workspaceId);
    const focusSnapshot = await engine.scan(workspaceId, {
      patterns: focusDomainScanPatterns(workspace),
    });
    focusSourceRevision = focusSnapshot.revision;
    const focusWorkbench = new FocusWorkbench(
      engine.resolver,
      engine.transactions,
      engine.artifacts,
    );
    for (const [sourcePath, treeId, filename] of focusTrees) {
      const source = focusSnapshot.files.find(
        (file) =>
          file.rootKind === 'mod' &&
          file.relativePath === sourcePath &&
          file.shadowedBy === undefined,
      );
      if (source === undefined) throw new Error(`Missing active focus source: ${sourcePath}`);
      const plan = importFocusTrees(parseClausewitz(source.bytes, source.displayPath)).plans.find(
        ({ id }) => id === treeId,
      );
      if (plan === undefined) throw new Error(`Missing focus tree ${treeId} in ${sourcePath}`);
      // The PNG is the game view: the Rust engine draws it from the game's own
      // sprites, textures, bitmap font and nationalfocusview.gui.
      const layout = await focusWorkbench.layoutAsync(plan, {});
      const view = await renderFocusGameView({
        workspace,
        plan,
        layout,
        index: focusSnapshot.index,
        language: 'l_english',
        scale: plan.focuses.length >= 200 ? 0.5 : 1,
        maxPixels: RENDER_MAX_PIXELS,
      });
      if (!view.ok) throw new Error(`Focus game view failed (${view.code}): ${view.message}`);
      const renderedImage = await sharp(view.png)
        .resize({ width: 2400, withoutEnlargement: true })
        .png()
        .toBuffer();
      await writeFile(path.join(outputRoot, filename), renderedImage);
      focusManifest.push({
        renderer: 'game view',
        width: view.report.width,
        height: view.report.height,
        missingAssets: view.report.missing.length,
        treeId,
        sourcePath,
        sourceSha256: source.sha256,
        nodes: plan.focuses.length,
        alternativePrerequisiteGroups: plan.focuses.reduce(
          (count, focus) =>
            count + focus.prerequisites.groups.filter((group) => group.focusIds.length > 1).length,
          0,
        ),
      });
    }

    if (!focusOnly) {
      const viewer = new TechnologyTreeViewer(engine);
      for (const [folderId, filename] of technologyFolders) {
        const result = await viewer.renderAndStore({
          workspaceId,
          view: 'folder',
          folderId,
          maxNodes: 1000,
          includeHtml: false,
        });
        await writeFile(path.join(outputRoot, filename), result.render.png);
        const report = JSON.parse(result.render.json) as {
          nodes: Array<{
            id: string;
            layoutSize?: string;
            placement?: { layoutWidth?: number; layoutHeight?: number };
          }>;
          iconCoverage: { rendered: number; requested: number; unresolvedSprites: string[] };
        };
        technologyManifest.push({
          folderId,
          graphRevision: result.graph.revision,
          nodes: report.nodes.length,
          omitted: result.render.omittedNodeCount,
          sourceAccurate: result.render.sourceAccurate,
          iconCoverage: report.iconCoverage,
          layouts: Object.fromEntries(
            ['small', 'large', 'unknown'].map((size) => [
              size,
              report.nodes.filter((node) => node.layoutSize === size).length,
            ]),
          ),
        });
      }
      viewer.clearCaches();
    }
  }
  let historicalChemicalManifest: unknown = priorManifest?.historicalChemical;
  if (!currentOnly) {
    const historicalRoot = path.join(temporaryRoot, 'historical-chemical-source');
    for (const relativePath of historicalChemicalSources) {
      const destination = path.join(historicalRoot, relativePath);
      await mkdir(path.dirname(destination), { recursive: true });
      const source = execFileSync(
        'git',
        ['show', `${historicalChemicalRevision}:${relativePath}`],
        {
          cwd: modRoot,
          maxBuffer: 16 * 1024 * 1024,
        },
      );
      await writeFile(destination, source);
    }
    const historicalConfiguration = serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(temporaryRoot, 'historical-state'),
      storageRoots: [
        path.join(temporaryRoot, 'historical-artifacts'),
        path.join(temporaryRoot, 'historical-cache'),
      ],
      workspaces: [
        {
          id: 'historical-chemical-comparison',
          name: 'Historical Chaos Redux chemical comparison',
          root: historicalRoot,
          dependencyRoots: [modRoot],
          gameRoot,
          kind: 'mod',
          artifactRoot: path.join(temporaryRoot, 'historical-artifacts'),
          cacheRoot: path.join(temporaryRoot, 'historical-cache'),
        },
      ],
    });
    const historicalEngine = new CoreEngine(
      await WorkspaceResolver.create(historicalConfiguration),
    );
    await historicalEngine.initialize();
    const historicalResult = await new TechnologyTreeViewer(historicalEngine).renderAndStore({
      workspaceId: 'historical-chemical-comparison',
      view: 'folder',
      folderId: 'chemical_warfare_folder',
      maxNodes: 1000,
      includeHtml: false,
    });
    await writeFile(
      path.join(outputRoot, 'chemical-historical-mcp.png'),
      historicalResult.render.png,
    );
    const historicalReport = JSON.parse(historicalResult.render.json) as {
      nodes: Array<{ id: string; layoutSize?: string }>;
      iconCoverage: { rendered: number; requested: number; unresolvedSprites: string[] };
    };
    historicalChemicalManifest = {
      sourceRevision: historicalChemicalRevision,
      overlaidSources: historicalChemicalSources,
      graphRevision: historicalResult.graph.revision,
      nodes: historicalReport.nodes.length,
      omitted: historicalResult.render.omittedNodeCount,
      sourceAccurate: historicalResult.render.sourceAccurate,
      iconCoverage: historicalReport.iconCoverage,
      layouts: Object.fromEntries(
        ['small', 'large', 'unknown'].map((size) => [
          size,
          historicalReport.nodes.filter((node) => node.layoutSize === size).length,
        ]),
      ),
    };
  }
  const packageJson = JSON.parse(
    await readFile(path.join(projectRoot, 'package.json'), 'utf8'),
  ) as {
    version: string;
  };
  await writeFile(
    path.join(outputRoot, 'manifest.json'),
    `${JSON.stringify(
      {
        toolVersion: packageJson.version,
        focusSourceRevision,
        focus: focusManifest,
        technology: technologyManifest,
        historicalChemical: historicalChemicalManifest,
        note: 'User-approved game captures and source-linked MCP renders; screenshots may differ in viewport and source revision.',
      },
      null,
      2,
    )}\n`,
  );
} finally {
  await rm(temporaryRoot, { recursive: true, force: true });
}
