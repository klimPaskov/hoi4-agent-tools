import type { CoreEngine } from '../core/engine.js';
import { compareCodeUnits } from '../core/canonical.js';
import {
  runEngineCheck,
  type EngineCheckFinding,
  type EngineCheckReport,
  type EngineCheckRequest,
} from '../core/engine-check.js';
import { ServiceError } from '../core/result.js';
import type { ResolvedWorkspace } from '../core/workspace.js';
import {
  PLAYSET_REFERENCE_KINDS,
  type CompatCheckRequest,
  type CompatPlaysetData,
} from '../schemas/compat.js';
import { bounded, clip, fitToBudget, type CompatServices } from './compat.js';
import { compatModFromWorkspace, resolveCompatMod, type CompatMod } from './compat-mods.js';

/**
 * `hoi4.compat_check` mode `playset` (issue 350): this mod after an ordered list of mods. The
 * engine's `check` reads the game, the playset and this mod as layers, applies each `replace_path`
 * and lets the last file at a path win, then resolves this mod's references against what is
 * still defined. A second run of the game with this mod and its own dependencies is the
 * baseline: a name both runs miss is the mod's own gap, not the playset's.
 */

type PlaysetKind = (typeof PLAYSET_REFERENCE_KINDS)[number];

const MISSING_CODES: ReadonlyMap<string, PlaysetKind> = new Map([
  ['REF_MISSING_COUNTRY_TAG', 'country_tag'],
  ['REF_MISSING_IDEOLOGY', 'ideology'],
  ['REF_MISSING_FOCUS', 'focus'],
  ['REF_MISSING_IDEA', 'idea'],
  ['REF_MISSING_TECHNOLOGY', 'technology'],
  ['REF_UNKNOWN_EFFECT', 'scripted_effect'],
  ['REF_UNKNOWN_TRIGGER', 'scripted_trigger'],
]);

const KIND_WORDS: Record<PlaysetKind, string> = {
  country_tag: 'country tags',
  ideology: 'ideologies',
  focus: 'focuses',
  idea: 'ideas',
  technology: 'technologies',
  scripted_effect: 'scripted effects',
  scripted_trigger: 'scripted triggers',
};

export interface MissingUse {
  kind: PlaysetKind;
  name: string;
  path: string;
  line: number;
}

/**
 * The references of the checked layer a report says are not defined, by kind. A call outside the
 * files the engine models whose only definition no longer loads (`OVERRIDE_BREAKS_REFERENCE`) is
 * a scripted trigger or effect by the folder its lost definition was in.
 */
export function missingUses(report: EngineCheckReport): MissingUse[] {
  const layer = report.inputs.layers.at(-1)?.name;
  const uses: MissingUse[] = [];
  for (const finding of report.findings) {
    if (finding.layer !== layer || finding.subject === undefined) continue;
    const kind = missingKind(finding);
    if (kind === undefined) continue;
    uses.push({ kind, name: finding.subject, path: finding.path, line: finding.line });
  }
  return uses;
}

function missingKind(finding: EngineCheckFinding): PlaysetKind | undefined {
  if (finding.code === 'OVERRIDE_BREAKS_REFERENCE')
    return /common\/scripted_triggers\//iu.test(finding.message)
      ? 'scripted_trigger'
      : 'scripted_effect';
  return MISSING_CODES.get(finding.code);
}

interface KindTally {
  kind: PlaysetKind;
  names: number;
  uses: number;
  missingAlone: number;
  items: Array<{ name: string; uses: number; path: string; line: number }>;
}

/** Per kind, the names the playset misses that the baseline does not, with their use counts. */
export function tallyMissing(
  playset: readonly MissingUse[],
  baseline: readonly MissingUse[],
): KindTally[] {
  const alone = new Set(baseline.map(({ kind, name }) => `${kind}\0${name}`));
  return PLAYSET_REFERENCE_KINDS.map((kind) => {
    const byName = new Map<string, { uses: number; path: string; line: number }>();
    const aloneNames = new Set<string>();
    for (const use of playset) {
      if (use.kind !== kind) continue;
      if (alone.has(`${kind}\0${use.name}`)) {
        aloneNames.add(use.name);
        continue;
      }
      const entry = byName.get(use.name);
      if (entry === undefined) byName.set(use.name, { uses: 1, path: use.path, line: use.line });
      else {
        entry.uses += 1;
        if (
          compareCodeUnits(use.path, entry.path) < 0 ||
          (use.path === entry.path && use.line < entry.line)
        ) {
          entry.path = use.path;
          entry.line = use.line;
        }
      }
    }
    const items = [...byName]
      .map(([name, entry]) => ({ name: clip(name, 256), ...entry, path: clip(entry.path, 512) }))
      .sort((left, right) => right.uses - left.uses || compareCodeUnits(left.name, right.name));
    return {
      kind,
      names: items.length,
      uses: items.reduce((sum, { uses }) => sum + uses, 0),
      missingAlone: aloneNames.size,
      items,
    };
  });
}

/** This mod's files that replace a playset mod's file at the same path. */
export function sameFileWithPlayset(
  report: EngineCheckReport,
  playsetLayers: ReadonlySet<string>,
): Array<{ path: string; replaces: string }> {
  const subject = report.inputs.layers.at(-1)?.name;
  const found: Array<{ path: string; replaces: string }> = [];
  for (const entry of report.overrides) {
    if (entry.winner !== subject) continue;
    const replaced = entry.replaced
      .map((value) => value.slice(0, Math.max(0, value.indexOf(':'))))
      .filter((layer) => playsetLayers.has(layer));
    const last = replaced.at(-1);
    if (last !== undefined) found.push({ path: clip(entry.path, 512), replaces: clip(last, 256) });
  }
  return found.sort((left, right) => compareCodeUnits(left.path, right.path));
}

export async function resolvePlayset(
  engine: CoreEngine,
  workspace: ResolvedWorkspace,
  values: readonly string[],
  principal?: string,
): Promise<CompatMod[]> {
  const mods: CompatMod[] = [];
  for (const value of values) {
    const mod = await resolveCompatMod(engine, workspace, value, principal);
    if (mods.some((existing) => existing.modRoot === mod.modRoot))
      throw new ServiceError('COMPAT_PLAYSET_DUPLICATE', `The playset names a mod twice: ${value}`);
    mods.push(mod);
  }
  return mods;
}

export async function checkPlaysetCompatibility(
  engine: CoreEngine,
  workspace: ResolvedWorkspace,
  input: CompatCheckRequest,
  principal?: string,
  signal?: AbortSignal,
  services: CompatServices = {},
): Promise<CompatPlaysetData> {
  const started = Date.now();
  const playset = await resolvePlayset(engine, workspace, input.playset ?? [], principal);
  const self = compatModFromWorkspace(workspace);
  const runCheck = services.runCheck ?? runEngineCheck;
  const options = signal === undefined ? {} : { signal };
  const base = {
    mod: workspace.modRoot,
    ...(workspace.gameRoot === undefined ? {} : { game: workspace.gameRoot }),
    includeDlc: workspace.dlcLayers.length > 0,
  } satisfies EngineCheckRequest;
  // One run after the other: each run of a large playset holds every layer in memory.
  const withPlayset = await runCheck(
    { ...base, dependencies: playset.map(({ modRoot }) => modRoot) },
    options,
  );
  const alone = await runCheck({ ...base, dependencies: [...self.dependencyRoots] }, options);

  const layers = withPlayset.inputs.layers;
  const playsetLayers = new Set(
    layers.filter((layer) => layer.kind === 'dependency').map((layer) => layer.name),
  );
  const tallies = tallyMissing(missingUses(withPlayset), missingUses(alone));
  const sameFile = sameFileWithPlayset(withPlayset, playsetLayers);
  const missingNames = tallies.reduce((sum, { names }) => sum + names, 0);
  const missingUsesTotal = tallies.reduce((sum, { uses }) => sum + uses, 0);
  const order = [
    ...playset.map(({ id, name }) => ({ id, name })),
    { id: self.id, name: self.name },
  ];
  const counted = tallies
    .filter(({ names }) => names > 0)
    .map(({ kind, names, uses }) => `${names} ${KIND_WORDS[kind]} (${uses} uses)`);
  const playsetNames = playset.map(({ name }) => name).join(', then ');
  const summary =
    missingNames === 0
      ? `After ${playsetNames}, every country tag, ideology, focus, idea, technology and scripted effect or trigger ${self.name} uses and the game defines is still defined. ${sameFile.length} of its files replace a playset file. Not a compatibility verdict.`
      : `After ${playsetNames}, ${self.name} uses ${missingNames} names the playset no longer defines (${missingUsesTotal} uses): ${counted.join(', ')}. ${sameFile.length} of its files replace a playset file.`;

  const build = (limit: number): CompatPlaysetData => ({
    mode: 'playset',
    workspace: { id: self.id, name: self.name },
    loadOrder: order,
    missingNames,
    missingUses: missingUsesTotal,
    missing: tallies.map(({ items, ...tally }) => ({
      ...tally,
      omitted: Math.max(0, items.length - limit),
      items: items.slice(0, limit),
    })),
    sameFile: bounded(sameFile, limit),
    summary: clip(summary, 600),
    notes: [
      'Load order: the game and its DLC, the playset in the order given, then this mod. Each replace_path and each file at the same path applies as in the game.',
      "A name is missing when this mod uses it, the playset does not define it, and the game with this mod and its own dependencies does. missingAlone counts names missing in both runs: the mod's own gaps.",
      'Only references the engine resolves in files it models are counted. History files, country colors, values such as original_tag, localisation, sprites, states, events and characters are not part of this list.',
      'A missing tag scope is dropped at load, a missing scripted trigger makes its limit true, and the other kinds read as false or do nothing.',
    ],
    durationMs: Date.now() - started,
  });
  return fitToBudget(build, input.limit);
}
