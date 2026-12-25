import { sharedResidentEngine } from '../../src/hoi4_agent_tools/core/resident-engine.js';

/**
 * Shared by the parity tests of a Rust port: collects every difference between the TypeScript
 * answer and the engine answer of one case, prints one line per case with the time of both sides,
 * and keeps a total so that a test fails only after its last case.
 */

const PRINTED_DIFFERENCES = 40;
const PRINTED_VALUE_LENGTH = 240;

export interface Difference {
  path: string;
  typescript: unknown;
  engine: unknown;
}

/** Why the engine cannot be compared, or `undefined` when it lists every operation. */
export async function engineNotBuilt(operations: readonly string[]): Promise<string | undefined> {
  try {
    const hello = await sharedResidentEngine().request('hello', {}, undefined, {});
    if (!hello.ok) return `not built: ${hello.message}`;
    const listed = (hello.response.result as { ops?: unknown }).ops;
    const known = new Set(Array.isArray(listed) ? listed : []);
    const missing = operations.filter((operation) => !known.has(operation));
    return missing.length === 0 ? undefined : `not built: no ${missing.join(', ')}`;
  } catch (error) {
    return `not built: ${error instanceof Error ? error.message : String(error)}`;
  }
}

/**
 * The value as it can be compared: a JSON value without the parts that legitimately differ
 * between two runs, which are times, the temporary folder and the tool version.
 */
export function comparable(value: unknown, roots: readonly string[]): unknown {
  const forms = roots
    .flatMap((root) => [
      JSON.stringify(root).slice(1, -1),
      root,
      root.replaceAll('\\', '/'),
      `\\\\?\\${root}`,
    ])
    .sort((left, right) => right.length - left.length);
  const text = (input: string): string => {
    let output = input;
    for (const form of forms) output = output.replaceAll(form, '<root>');
    return output.replace(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z/gu, '<time>');
  };
  const walk = (input: unknown): unknown => {
    if (typeof input === 'string') return text(input);
    if (Array.isArray(input)) return input.map(walk);
    if (input === null || typeof input !== 'object') return input;
    return Object.fromEntries(
      Object.entries(input)
        .filter(([key, item]) => key !== 'toolVersion' && item !== undefined)
        .map(([key, item]) => [key, walk(item)]),
    );
  };
  return walk(JSON.parse(JSON.stringify(value ?? null)) as unknown);
}

export function differences(typescript: unknown, engine: unknown, path = '$'): Difference[] {
  if (Object.is(typescript, engine)) return [];
  if (Array.isArray(typescript) && Array.isArray(engine)) {
    const found: Difference[] = [];
    if (typescript.length !== engine.length)
      found.push({ path: `${path}.length`, typescript: typescript.length, engine: engine.length });
    for (let index = 0; index < Math.max(typescript.length, engine.length); index += 1)
      for (const item of differences(typescript[index], engine[index], `${path}[${index}]`))
        found.push(item);
    return found;
  }
  if (isObject(typescript) && isObject(engine)) {
    const found: Difference[] = [];
    for (const key of new Set([...Object.keys(typescript), ...Object.keys(engine)]))
      for (const item of differences(typescript[key], engine[key], `${path}.${key}`))
        found.push(item);
    return found;
  }
  return [{ path, typescript, engine }];
}

function isObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function printed(value: unknown): string {
  const text = value === undefined ? 'absent' : JSON.stringify(value);
  return text.length > PRINTED_VALUE_LENGTH ? `${text.slice(0, PRINTED_VALUE_LENGTH)}...` : text;
}

export class ParityReport {
  readonly failed: string[] = [];

  record(
    tool: string,
    name: string,
    found: readonly Difference[],
    time: { typescriptMs: number; engineMs: number },
  ): void {
    const verdict = found.length === 0 ? 'equal' : `${found.length} differences`;
    const lines = [`PARITY ${tool} ${name} ${verdict}`];
    for (const item of found.slice(0, PRINTED_DIFFERENCES))
      lines.push(
        `  ${item.path}: typescript=${printed(item.typescript)} engine=${printed(item.engine)}`,
      );
    lines.push(
      `TIME ${tool} ${name} typescript=${time.typescriptMs.toFixed(1)}ms engine=${time.engineMs.toFixed(1)}ms`,
    );
    process.stdout.write(`${lines.join('\n')}\n`);
    if (found.length > 0) this.failed.push(`${tool} ${name}: ${found.length}`);
  }
}

export async function timed<T>(run: () => Promise<T>): Promise<{ value: T; ms: number }> {
  const started = performance.now();
  const value = await run();
  return { value, ms: performance.now() - started };
}
