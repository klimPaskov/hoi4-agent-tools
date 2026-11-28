import { z } from 'zod/v4';
import { callEngineOperation } from '../core/engine-operation.js';
import type { ScanSnapshot } from '../core/engine.js';
import type { ProposedOverlayResult } from '../core/source-overlay.js';
import type { ScannedFile } from '../core/scanner.js';

/**
 * The decision inspection on the Rust engine (ADR 0089, packet P7): the inventory, the gates, the
 * cost and lifecycle of a decision under declared scenarios, and the comparison with a proposed
 * overlay. The TypeScript service keeps the scan, the overlay, the AI weight analysis, the report
 * artifact and the result. The engine reads the baseline files from their paths; the bytes of an
 * overlay file that exists only in memory travel in the request payload.
 */

export interface AiSubject {
  kind: 'decision' | 'mission';
  path: string;
  hasAiWillDo: boolean;
}

export interface DecisionEngineAnswer {
  analysis: unknown;
  sourceComplete: boolean;
  decisions: number;
  categories: number;
  overrides: number;
  decisionIds?: string[];
  decisionIdsTruncated?: boolean;
  unresolvedDefinitions: number;
  unresolvedSample?: Array<{ id: string; path: string; reason: string }>;
  outcomes?: Array<Record<string, unknown>>;
  filesScanned?: string[];
  aiSubjects?: { baseline: AiSubject | null; proposed: AiSubject | null };
}

const answerSchema = z.looseObject({
  analysis: z.unknown(),
  sourceComplete: z.boolean(),
  decisions: z.number(),
  categories: z.number(),
  overrides: z.number(),
  unresolvedDefinitions: z.number(),
});

function wireFile(file: ScannedFile): Record<string, unknown> {
  return {
    absolutePath: file.absolutePath,
    displayPath: file.displayPath,
    relativePath: file.relativePath,
    rootKind: file.rootKind,
    loadOrder: file.loadOrder,
    size: Math.trunc(file.size),
    modifiedMs: Math.trunc(file.modifiedMs),
    sha256: file.sha256,
    ...(file.shadowedBy === undefined ? {} : { shadowedBy: file.shadowedBy }),
  };
}

function wireSnapshot(snapshot: ScanSnapshot, files: Record<string, unknown>[]) {
  return {
    workspaceId: snapshot.workspaceId,
    revision: snapshot.revision,
    complete: snapshot.complete,
    skippedSourceCount: snapshot.skippedSourceCount,
    files,
  };
}

export async function inspectDecisionOnEngine(input: {
  mode: 'inventory' | 'inspect' | 'compare';
  id: string | undefined;
  scenarios: readonly unknown[];
  baseline: ScanSnapshot;
  overlay: ProposedOverlayResult | undefined;
  expectedRevision: string | undefined;
  signal: AbortSignal | undefined;
}): Promise<DecisionEngineAnswer> {
  const { overlay } = input;
  const payloadSlices: Array<{ index: number; offset: number; length: number }> = [];
  const chunks: Buffer[] = [];
  let proposed: ReturnType<typeof wireSnapshot> | undefined;
  if (overlay !== undefined) {
    // A file the overlay adds or replaces exists only in memory; the engine gets its bytes.
    const virtual = new Set(
      overlay.changes.filter(({ change }) => change !== 'removed').map(({ path }) => path),
    );
    let offset = 0;
    proposed = wireSnapshot(
      overlay.snapshot,
      overlay.snapshot.files.map((file, index) => {
        if (virtual.has(file.displayPath)) {
          payloadSlices.push({ index, offset, length: file.bytes.length });
          chunks.push(file.bytes);
          offset += file.bytes.length;
        }
        return wireFile(file);
      }),
    );
  }
  const payload = chunks.length === 0 ? undefined : Buffer.concat(chunks);
  const { payload: answer } = await callEngineOperation({
    op: 'decision.inspect',
    body: {
      mode: input.mode,
      ...(input.id === undefined ? {} : { decisionId: input.id }),
      scenarios: input.scenarios,
      baseline: wireSnapshot(input.baseline, input.baseline.files.map(wireFile)),
      ...(proposed === undefined ? {} : { proposed, payloadSlices }),
      ...(input.expectedRevision === undefined ? {} : { expectedRevision: input.expectedRevision }),
    },
    ...(payload === undefined ? {} : { payload }),
    result: z.looseObject({ format: z.literal('json') }),
    ...(input.signal === undefined ? {} : { options: { signal: input.signal } }),
  });
  return answerSchema.parse(JSON.parse(answer.toString('utf8'))) as unknown as DecisionEngineAnswer;
}
