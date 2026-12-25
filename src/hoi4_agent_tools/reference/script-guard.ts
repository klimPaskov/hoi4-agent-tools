import { stat } from 'node:fs/promises';
import path from 'node:path';
import type { z } from 'zod/v4';
import { globFiles } from '../core/file-glob.js';
import { checkedLayerName, type EngineCheckReport } from '../core/engine-check.js';
import { ServiceError } from '../core/result.js';
import type { scriptGuardDataSchema, scriptGuardRequestSchema } from '../schemas/modder-tools.js';

/**
 * `hoi4.script_guard`: every effect, trigger and modifier in the files an agent wrote, checked
 * against the installed game's documentation and the scripted helpers and modifiers the loaded
 * files define. The engine's whole-mod check (`hoi4-engine check`) makes the judgement; this
 * picks the agent's files and reports what nothing documents or defines.
 */

type Input = z.infer<typeof scriptGuardRequestSchema>;
type Output = z.infer<typeof scriptGuardDataSchema>;

/** The engine codes for a name that nothing documents or defines, by the kind of name. */
const INVENTED: Readonly<Record<string, 'effect' | 'trigger' | 'modifier'>> = {
  REF_UNKNOWN_EFFECT: 'effect',
  REF_UNKNOWN_TRIGGER: 'trigger',
  LINT_UNKNOWN_MODIFIER: 'modifier',
};

/** Script validation's own certain findings, which the guard reports beside invented names. */
export const SCRIPT_RULE_CODES: ReadonlySet<string> = new Set([
  'SCRIPT_HSE_FROM_UNSET',
  'SCRIPT_CREATE_UNIT_IN_COUNTRY',
]);

/** Engine rules about the script extender and about measured engine facts. */
export function isRuleCode(code: string): boolean {
  return (
    code.startsWith('HSE_') ||
    [
      'LINT_CONSTANT_BASE_RANDOM',
      'LINT_OWNER_ID_ZERO',
      'LINT_CONSTANT_NOT_READ',
      'LINT_COPY_TAG_EVENT_TARGET',
      'LINT_MODIFIERS_HIDE_GAME',
      'LINT_STORED_TARGET_NOT_READ',
      'LINT_BORDER_WAR_INCOMPLETE',
    ].includes(code)
  );
}

/** The lines of a file that the engine's rules can judge only with the whole mod loaded. */
const RULE_LINES: readonly RegExp[] = [
  /\bhse_/iu,
  /\bai_will_do\s*=\s*\{(?:[^{}]|\{[^{}]*\})*?\bbase\s*=\s*"?constant:/iu,
  /\b(?:OWNER|CONTROLLER)\.id\b/iu,
  /_tag\s*=\s*event_target:/iu,
  /\b(?:add_opinion_modifier|reverse_add_opinion_modifier|remove_opinion_modifier|has_opinion|diplomatic_relation|add_to_war)\s*=\s*\{[^{}]*\b(?:target|country|enemy|targeted_alliance)\s*=\s*"?var:/iu,
  /\b(?:has_opinion|has_railway_level)\s*=\s*\{(?:[^{}]|\{[^{}]*\})*?constant:/iu,
  /\badd_tech_bonus\s*=\s*\{(?:[^{}]|\{[^{}]*\})*?\bbonus\s*=\s*"?constant:/iu,
  // Only a border war that lacks a side.
  /\bcancel_border_war\s*=\s*\{(?![^{}]*\battacker\b[^{}]*\bdefender\b|[^{}]*\bdefender\b[^{}]*\battacker\b)/iu,
];

/**
 * Whether a file check needs the engine's whole-mod check, which takes seconds on a large mod:
 * only for a file that names the extender or holds a line a measured rule can report.
 */
export function needsRules(relativePath: string, text: string): boolean {
  const file = relativePath.replaceAll('\\', '/').toLowerCase();
  if (file.startsWith('common/modifiers/'))
    return file.slice('common/modifiers/'.length) < '00_static_modifiers.txt';
  const code = text.replace(/#[^\n]*/gu, '');
  if (file.startsWith('common/mtth/') && /\bbase\s*=\s*"?constant:/iu.test(code)) return true;
  return RULE_LINES.some((line) => line.test(code));
}

export type GuardProblem = Output['problems'][number];
const MAX_PROBLEMS = 40;

/** Script and modifier files an agent writes; other files hold no effects or triggers. */
const SCRIPT_PATTERNS = ['events/**/*.txt', 'common/**/*.txt', 'history/**/*.txt'];
const MAX_FILES = 200;
const MAX_INVENTED = 40;

function normalized(relativePath: string): string {
  return relativePath.replaceAll('\\', '/').replace(/^mod:/u, '').replace(/^\.\//u, '');
}

/**
 * The files to guard: the named ones, or the mod's script files changed in the last
 * `sinceMinutes`. File times decide, not Git, so a mod's repository settings never run.
 */
export async function guardedFiles(
  modRoot: string,
  input: Pick<Input, 'paths' | 'sinceMinutes'>,
  now = Date.now(),
  signal?: AbortSignal,
): Promise<{ files: string[]; candidates: number }> {
  if (input.paths !== undefined) {
    const files: string[] = [];
    for (const requested of input.paths) {
      const relative = normalized(requested);
      const absolute = path.resolve(modRoot, relative);
      if (path.isAbsolute(relative) || !absolute.startsWith(path.resolve(modRoot) + path.sep))
        throw new ServiceError(
          'SCRIPT_GUARD_PATH_OUTSIDE_MOD',
          `Pass paths inside the mod, such as events/my_events.txt, not ${requested}`,
        );
      const info = await stat(absolute).catch(() => undefined);
      if (info?.isFile() !== true)
        throw new ServiceError(
          'SCRIPT_GUARD_FILE_NOT_FOUND',
          `The mod has no file ${relative}. The guard checks only the mod's own files, not those of the game or a dependency`,
        );
      files.push(relative);
    }
    return { files: [...new Set(files)], candidates: files.length };
  }
  const since = now - input.sinceMinutes * 60_000;
  const all = await globFiles(SCRIPT_PATTERNS, {
    cwd: modRoot,
    caseSensitive: false,
    ...(signal === undefined ? {} : { signal }),
  });
  const changed: Array<{ file: string; modified: number }> = [];
  for (const file of all) {
    const info = await stat(path.join(modRoot, file)).catch(() => undefined);
    if (info !== undefined && info.mtimeMs >= since) changed.push({ file, modified: info.mtimeMs });
  }
  changed.sort((left, right) => right.modified - left.modified);
  return {
    files: changed.slice(0, MAX_FILES).map(({ file }) => normalized(file)),
    candidates: changed.length,
  };
}

/** A name in a guarded file that nothing documents or defines. */
export interface InventedName {
  name: string;
  kind: 'effect' | 'trigger' | 'modifier';
  path: string;
  line: number;
  context?: string;
  suggestion?: string;
  message: string;
}

/**
 * The invented names in the guarded files: the engine's findings, plus the names script
 * validation could not resolve, such as a trigger compared with `>`, which the engine's check
 * does not read as a command. A name both report counts once.
 */
export function inventedNames(
  report: EngineCheckReport,
  files: readonly string[],
  candidates: number,
  unresolved: readonly InventedName[] = [],
  checked: readonly GuardProblem[] = [],
): Output {
  const layer = checkedLayerName(report);
  const wanted = new Set(files.map((file) => file.toLowerCase()));
  const found: InventedName[] = report.findings
    .filter(
      (finding) =>
        INVENTED[finding.code] !== undefined &&
        finding.layer === layer &&
        wanted.has(normalized(finding.path).toLowerCase()),
    )
    .map((finding) => ({
      name: finding.subject ?? '',
      kind: INVENTED[finding.code]!,
      path: normalized(finding.path),
      line: Math.max(1, finding.line),
      ...(finding.context === undefined ? {} : { context: finding.context }),
      ...(finding.suggestion === undefined ? {} : { suggestion: finding.suggestion }),
      message: finding.message,
    }));
  const seen = new Set(found.map(({ path: file, line, name }) => `${file}\0${line}\0${name}`));
  for (const name of unresolved) {
    const key = `${normalized(name.path)}\0${name.line}\0${name.name}`;
    if (seen.has(key) || !wanted.has(normalized(name.path).toLowerCase())) continue;
    seen.add(key);
    found.push({ ...name, path: normalized(name.path) });
  }
  found.sort(
    (left, right) =>
      (left.path < right.path ? -1 : left.path > right.path ? 1 : 0) || left.line - right.line,
  );
  const counts = { effect: 0, trigger: 0, modifier: 0 };
  const perFile = new Map<string, number>();
  for (const name of found) {
    counts[name.kind] += 1;
    perFile.set(name.path, (perFile.get(name.path) ?? 0) + 1);
  }
  // Rules the engine judges in the guarded files, such as a use of the script extender.
  const problems: GuardProblem[] = [
    ...checked.map((problem) => ({ ...problem, path: normalized(problem.path) })),
    ...report.findings
      .filter(
        (finding) =>
          isRuleCode(finding.code) &&
          finding.severity !== 'info' &&
          finding.layer === layer &&
          wanted.has(normalized(finding.path).toLowerCase()),
      )
      .map((finding) => ({
        code: finding.code,
        severity: finding.severity === 'error' ? ('error' as const) : ('warning' as const),
        path: normalized(finding.path),
        line: Math.max(1, finding.line),
        message: finding.message,
      })),
  ].sort(
    (left, right) =>
      (left.path < right.path ? -1 : left.path > right.path ? 1 : 0) || left.line - right.line,
  );
  return {
    verdict: found.length > 0 ? 'invented' : problems.length > 0 ? 'problems' : 'clean',
    filesChecked: files.length,
    filesOmitted: Math.max(0, candidates - files.length),
    counts,
    files: files.map((file) => ({ path: file, invented: perFile.get(file) ?? 0 })).slice(0, 50),
    invented: found.slice(0, MAX_INVENTED).map((name) => ({
      name: name.name.slice(0, 256),
      kind: name.kind,
      path: name.path.slice(0, 1024),
      line: name.line,
      ...(name.context === undefined ? {} : { context: name.context.slice(0, 256) }),
      ...(name.suggestion === undefined ? {} : { suggestion: name.suggestion.slice(0, 256) }),
      message: name.message.slice(0, 300),
    })),
    inventedOmitted: Math.max(0, found.length - MAX_INVENTED),
    problems: problems.slice(0, MAX_PROBLEMS).map((problem) => ({
      ...problem,
      path: problem.path.slice(0, 1024),
      message: problem.message.slice(0, 400),
    })),
    problemsOmitted: Math.max(0, problems.length - MAX_PROBLEMS),
  };
}
