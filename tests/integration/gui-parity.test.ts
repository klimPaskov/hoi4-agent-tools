import { cp, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { gunzipSync } from 'node:zlib';
import sharp from 'sharp';
import { afterAll, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { sharedResidentEngine } from '../../src/hoi4_agent_tools/core/resident-engine.js';
import { ServiceError } from '../../src/hoi4_agent_tools/core/result.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { buildGuiSourceGraph } from '../../src/hoi4_agent_tools/gui/source-graph.js';
import { ScriptedGuiStudio } from '../../src/hoi4_agent_tools/gui/studio.js';
import { inspectGui } from '../../src/hoi4_agent_tools/gui/tool-operations.js';

/**
 * The TypeScript GUI code against the Rust engine on the same synthetic input. Every case prints
 * `PARITY <tool> <case> equal`, `... <n> differences` with the first 40, or `... not built` when the
 * engine has no such operation (or there is no engine), with the time of both sides. The test
 * fails only at the end, after every case has run.
 */

const PRINTED_DIFFERENCES = 40;
const REQUEST = { timeoutMs: 280_000 };
/** Keys whose values name a moment, a duration or a version. */
const IGNORED_KEYS = new Set(['createdAt', 'updatedAt', 'durationMs', 'elapsedMs', 'toolVersion']);
const WINDOW = 'synthetic_gui_window';

const temporaryRoots: string[] = [];
const failures: string[] = [];

afterAll(async () => {
  await Promise.all(
    temporaryRoots.splice(0).map((root) => rm(root, { recursive: true, force: true })),
  );
});

async function engineOperations(): Promise<Set<string>> {
  const hello = await sharedResidentEngine().request('hello', {}, undefined, {});
  if (!hello.ok) return new Set();
  const { ops } = hello.response.result as { ops?: unknown };
  return new Set(Array.isArray(ops) ? (ops as string[]) : []);
}

async function write(root: string, relative: string, content: string): Promise<void> {
  await mkdir(path.dirname(path.join(root, relative)), { recursive: true });
  await writeFile(path.join(root, relative), content);
}

/** Constructs the fixture workspace does not have: fonts, focus inlays, decisions, faults. */
async function addSyntheticBranches(modRoot: string): Promise<void> {
  await write(
    modRoot,
    'gfx/fonts/parity.font',
    `fontfiles = { name = "parity_set"
      group = { languages = { l_english } files = { "fonts//parity_regular.ttf" } }
      group = { languages = { l_korean } files = { "fonts\\parity_cjk.ttf" } }
    }\n`,
  );
  await write(
    modRoot,
    'interface/parity.gfx',
    `bitmapfonts = {
      textcolors = { G = { 0 255 0 } R = { 1.0 0.2 0.2 } }
      truetypefont = { name = "parity_font" fontfiles = "parity_set" size = 14 line_height = 16
        baseline = 12 antialias = no color = 0xffeecc88 border_color = { 0 0 0 }
        language_override = { languages = { l_korean } size = 16 color = 0x112233 } }
      bitmapfont_override = { name = "parity_font" languages = { l_russian } path = "fonts/none" }
    }
    spriteTypes = {
      corneredTileSpriteType = { name = "GFX_parity_tile" textureFile = "gfx/interface/missing.dds"
        borderSize = { x = 4 y = 4 } size = { width = 32 height = 32 } tilingCenter = yes }
      spriteType = { name = "GFX_parity_masked" textureFile = "gfx/interface/synthetic_gui/card.tga"
        noOfFrames = 2 animation = { animationmaskfile = "x" } static_fallback = "GFX_absent" }
    }\n`,
  );
  await write(
    modRoot,
    'interface/parity.gui',
    `@gap = 8
    guiTypes = {
      containerWindowType = { name = "parity_window" position = { x = @gap y = -1.5 } size = { width = 200 height = 100 }
        iconType = { name = "parity_icon" spriteType = "GFX_parity_masked" madeUpKey = yes madeUpKey = no }
        instantTextBoxType = { name = "parity_text" text = "PARITY_TITLE" font = "parity_font" }
        buttonType = { name = "parity_button" buttontext = "Plain words!" pdx_tooltip = "MISSING_PARITY_KEY" }
        iconType = { name = "parity_missing" spriteType = "GFX_does_not_exist" }
      }
    }\n`,
  );
  await write(
    modRoot,
    'common/focus_inlay_windows/parity.txt',
    `parity_inlay = { window_name = "parity_window" internal = yes visible = { always = yes }
      scripted_images = { parity_icon = { GFX_parity_tile = { has_war = yes } GFX_parity_masked = yes } }
      scripted_progressbars = { parity_bar = { max = 10 } }
      scripted_buttons = { parity_button = { available = { always = no } click_effect = { add_political_power = -25 add_stability = -0.05 } } }
    }\n`,
  );
  await write(
    modRoot,
    'common/scripted_guis/parity.txt',
    `scripted_gui = { parity_gui = { context_type = decision_category window_name = "parity_window"
      parent_window_token = tech_window parent_scripted_gui = absent_gui
      effects = { parity_button_shift_right_click = { add_manpower = -100 } }
      triggers = { parity_button_click_enabled = { always = yes } parity_text_visible = { has_war = yes } }
      properties = { parity_icon = { frame = 2 } }
      dynamic_lists = { parity_list = { entry_container = "parity_window" country_scope_entry_container = "absent" } }
      ai_weights = { parity_button_click = { base = 1 } }
      ai_enabled = { always = yes }
    } }\n`,
  );
  await write(
    modRoot,
    'common/decisions/categories/parity.txt',
    'parity_category = { scripted_gui = parity_gui }\n',
  );
  await write(modRoot, 'common/decision_categories/parity.txt', 'c = { scripted_gui = absent }\n');
  await write(
    modRoot,
    'localisation/english/parity_l_english.yml',
    '\uFEFFl_english:\n PARITY_TITLE:0 "Title $PARITY_PART$ and $PARITY_PART|Y$"\n PARITY_PART:0 "part"\n',
  );
  await write(
    modRoot,
    'localisation/english/replace/parity_l_english.yml',
    '\uFEFFl_english:\n PARITY_TITLE:0 "Replaced $PARITY_PART$"\n',
  );
  await write(modRoot, 'interface/parity_broken.gui', 'guiTypes = { iconType = { name = "a"\n');
  await write(modRoot, 'hoi4_agent/animation_sources/parity_broken/manifest.json', '{"a":1}\n');
}

async function workspaceFixture(extra: boolean) {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-gui-parity-'));
  temporaryRoots.push(root);
  const modRoot = path.join(root, 'mod');
  await cp(path.resolve('fixtures/gui/workspace'), modRoot, { recursive: true });
  if (extra) await addSyntheticBranches(modRoot);
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaceStorageRoot: path.join(root, 'storage'),
      workspaces: [{ id: 'parity', name: 'Parity', root: modRoot }],
    }),
  );
  const engine = new CoreEngine(resolver);
  return { root, engine, studio: new ScriptedGuiStudio(engine) };
}

type Fixture = Awaited<ReturnType<typeof workspaceFixture>>;

/** What a side gave: its value, or the refusal. */
async function outcome(run: () => Promise<unknown>): Promise<{ value: unknown; millis: number }> {
  const started = performance.now();
  try {
    const value = await run();
    return { value, millis: performance.now() - started };
  } catch (error) {
    const millis = performance.now() - started;
    if (!(error instanceof ServiceError)) throw error;
    const { code, message, details } = error;
    return { value: { refused: { code, message, details } }, millis };
  }
}

async function onEngine(op: string, body: Record<string, unknown>): Promise<unknown> {
  const answer = await sharedResidentEngine().request(op, body, undefined, REQUEST);
  if (answer.ok)
    return answer.response.payload.length === 0
      ? answer.response.result
      : (JSON.parse(answer.response.payload.toString('utf8')) as unknown);
  if (answer.kind !== 'error') throw new Error(answer.message);
  throw new ServiceError(answer.code, answer.message, answer.details);
}

/** The value as it goes over the wire, with the temporary folder taken out of its strings. */
function portable(value: unknown, root: string): unknown {
  const forms = [root, root.replaceAll('\\', '/'), JSON.stringify(root).slice(1, -1)];
  return JSON.parse(JSON.stringify(value ?? null), (key, entry: unknown) => {
    if (IGNORED_KEYS.has(key)) return undefined;
    if (typeof entry !== 'string') return entry;
    return forms.reduce((text, form) => text.replaceAll(form, '<root>'), entry);
  }) as unknown;
}

function differences(left: unknown, right: unknown, at: string, found: string[]): void {
  if (left === right) return;
  const object = (value: unknown): value is Record<string, unknown> =>
    typeof value === 'object' && value !== null;
  if (object(left) && object(right) && Array.isArray(left) === Array.isArray(right)) {
    for (const key of new Set([...Object.keys(left), ...Object.keys(right)]))
      differences(left[key], right[key], `${at}.${key}`, found);
    return;
  }
  const show = (value: unknown) =>
    (value === undefined ? 'absent' : JSON.stringify(value)).slice(0, 200);
  found.push(`${at}: typescript ${show(left)} engine ${show(right)}`);
}

async function pictureDifference(left: Buffer, right: Buffer, at: string, found: string[]) {
  const [a, b] = await Promise.all(
    [left, right].map((png) =>
      sharp(png).ensureAlpha().raw().toBuffer({ resolveWithObject: true }),
    ),
  );
  if (a!.info.width !== b!.info.width || a!.info.height !== b!.info.height) {
    found.push(
      `${at}: typescript ${a!.info.width}x${a!.info.height} engine ${b!.info.width}x${b!.info.height}`,
    );
    return;
  }
  let pixels = 0;
  for (let offset = 0; offset < a!.data.length; offset += 4)
    if (a!.data.compare(b!.data, offset, offset + 4, offset, offset + 4) !== 0) pixels += 1;
  if (pixels > 0) found.push(`${at}: ${pixels} different pixels`);
}

function report(
  tool: string,
  name: string,
  found: readonly string[],
  typescript: number,
  engine: number,
): void {
  const verdict = found.length === 0 ? 'equal' : `${found.length} differences`;
  console.log(
    [
      `PARITY ${tool} ${name} ${verdict} (typescript ${typescript.toFixed(0)} ms, engine ${engine.toFixed(0)} ms)`,
      ...found.slice(0, PRINTED_DIFFERENCES).map((line) => `  ${line}`),
    ].join('\n'),
  );
  if (found.length > 0) failures.push(`${tool} ${name}: ${found.length}`);
}

/** The result of a tool call with the content of every artifact it links, pictures apart. */
async function withArtifacts(fixture: Fixture, result: unknown) {
  const workspace = fixture.engine.resolver.get('parity');
  const contents: Record<string, unknown> = {};
  const pictures = new Map<string, Buffer>();
  const { artifacts } = result as { artifacts?: { uri: string; name: string }[] };
  for (const { uri, name } of artifacts ?? []) {
    const stored = await fixture.engine.artifacts.read(workspace, uri);
    const bytes = name.endsWith('.gz') ? gunzipSync(stored.bytes) : stored.bytes;
    if (name.endsWith('.png')) pictures.set(name, bytes);
    else if (/\.json(?:\.gz)?$/u.test(name))
      contents[name] = JSON.parse(bytes.toString('utf8')) as unknown;
    else contents[name] = bytes.toString('utf8');
  }
  return { value: { result, contents }, pictures };
}

interface InspectCase {
  name: string;
  input: Record<string, unknown>;
}

const baseline = { id: 'parity', state: 'normal' };
const inspectCases: InspectCase[] = [
  { name: 'workspace', input: {} },
  { name: 'window-without-scenario', input: { windowName: WINDOW } },
  { name: 'window-with-scenario', input: { windowName: WINDOW, scenario: baseline } },
  {
    name: 'related-scenarios',
    input: {
      windowName: WINDOW,
      scenario: baseline,
      relatedScenarios: [{ id: 'parity-locked', state: 'locked' }],
    },
  },
  {
    name: 'no-generated-scenarios',
    input: { windowName: WINDOW, scenario: baseline, generatedScenarios: { enabled: false } },
  },
  {
    name: 'refused-GUI_WINDOW_NOT_FOUND',
    input: { windowName: 'no_such_window', scenario: baseline },
  },
  {
    name: 'refused-GUI_SCENARIO_LIST_KEYS_BLOCKED',
    input: {
      windowName: WINDOW,
      scenario: {
        ...baseline,
        lists: Object.fromEntries(Array.from({ length: 257 }, (_, index) => [`l${index}`, []])),
      },
    },
  },
  {
    name: 'refused-GUI_SCENARIO_ROWS_BLOCKED',
    input: {
      windowName: WINDOW,
      scenario: { ...baseline, lists: { rows: Array.from({ length: 10_001 }, () => ({})) } },
    },
  },
  {
    name: 'refused-GUI_SCENARIO_STRINGS_BLOCKED',
    input: {
      windowName: WINDOW,
      scenario: { ...baseline, localisation: { LONG: 'x'.repeat(1_000_001) } },
    },
  },
];

describe('GUI parity between TypeScript and the engine', () => {
  it('builds the same source graph', async () => {
    const operations = await engineOperations();
    for (const extra of [false, true]) {
      const fixture = await workspaceFixture(extra);
      const { files } = await fixture.studio.scan('parity');
      const cases = [
        { name: 'all-files', keys: [] as string[], maximum: undefined },
        { name: 'additional-keys', keys: ['PARITY_PART', 'NOT_DEFINED'], maximum: undefined },
        { name: 'refused-GUI_LOCALISATION_BUDGET_BLOCKED', keys: [], maximum: 1 },
        { name: 'refused-GUI_LOCALISATION_BUDGET_INVALID', keys: [], maximum: 0 },
      ];
      for (const { name, keys, maximum } of cases) {
        const label = `${extra ? 'synthetic' : 'fixture'}-${name}`;
        if (!operations.has('gui.source_graph')) {
          console.log(`PARITY source_graph ${label} not built`);
          continue;
        }
        const limits: { maximumLocalisationCandidates?: number } =
          maximum === undefined ? {} : { maximumLocalisationCandidates: maximum };
        const typescript = await outcome(async () =>
          Promise.resolve(buildGuiSourceGraph(files, undefined, keys, limits)),
        );
        const engine = await outcome(() =>
          onEngine('gui.source_graph', {
            files: files.map(({ bytes: _bytes, ...file }) => file),
            additionalLocalisationKeys: keys,
            ...limits,
          }),
        );
        const found: string[] = [];
        differences(
          portable(typescript.value, fixture.root),
          portable(engine.value, fixture.root),
          '$',
          found,
        );
        report('source_graph', label, found, typescript.millis, engine.millis);
      }
    }
    expect(failures.filter((line) => line.startsWith('source_graph'))).toEqual([]);
  });

  it('answers gui_inspect the same', async () => {
    const operations = await engineOperations();
    for (const { name, input } of inspectCases) {
      if (!operations.has('tool.gui_inspect')) {
        console.log(`PARITY gui_inspect ${name} not built`);
        continue;
      }
      // A fresh workspace for each case, so that neither side starts with a warm cache.
      const fixture = await workspaceFixture(false);
      const workspace = fixture.engine.resolver.get('parity');
      const typescript = await outcome(() =>
        inspectGui(fixture.engine, fixture.studio, input as Parameters<typeof inspectGui>[2], {
          workspaceId: 'parity',
          progress: () => Promise.resolve(),
        }),
      );
      const engine = await outcome(() =>
        onEngine('tool.gui_inspect', { arguments: input, workspace }),
      );
      const left = await withArtifacts(fixture, typescript.value);
      const right = await withArtifacts(fixture, engine.value);
      const found: string[] = [];
      differences(
        portable(left.value, fixture.root),
        portable(right.value, fixture.root),
        '$',
        found,
      );
      for (const [picture, bytes] of left.pictures) {
        const other = right.pictures.get(picture);
        if (other === undefined) found.push(`$.pictures.${picture}: absent on the engine`);
        else await pictureDifference(bytes, other, `$.pictures.${picture}`, found);
      }
      report('gui_inspect', name, found, typescript.millis, engine.millis);
    }
    expect(failures.filter((line) => line.startsWith('gui_inspect'))).toEqual([]);
  });
});
