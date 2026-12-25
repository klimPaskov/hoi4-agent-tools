import { describe, expect, it } from 'vitest';
import { emptyServiceResult, ServiceError } from '../../src/hoi4_agent_tools/core/result.js';
import { publicServiceErrorDetails } from '../../src/hoi4_agent_tools/core/operation-result.js';
import {
  errorResult,
  MAX_INLINE_ARTIFACT_LINKS,
  MAX_CONTENT_RESOURCE_LINKS,
  MAX_INLINE_DIAGNOSTICS,
  MAX_INLINE_VALIDATION_CHECKS,
  MAX_INLINE_FILES_SCANNED,
  MAX_TOOL_RESULT_BYTES,
  setInlineFilesScanned,
  toolResult,
} from '../../src/hoi4_agent_tools/mcp/server/result.js';

describe('MCP error privacy', () => {
  it('explains rewrite structure limits using only bounded numeric counts', () => {
    const output = errorResult(
      new ServiceError('TRANSACTION_STRUCTURE_LIMIT', 'Private internal failure', {
        files: 5_001,
        filesLimit: 5_000,
        diagnostics: 120,
        diagnosticsLimit: 100,
        artifacts: 'private source contents',
        checks: Number.POSITIVE_INFINITY,
        checksLimit: -1,
        operations: 1.5,
        readDependencies: Number.MAX_SAFE_INTEGER + 1,
        transactionId: 'txn_private',
        planHash: 'private hash',
        absolutePath: 'C:/private/path',
        cause: 'private cause',
      }),
      'test',
    );
    expect(output.structuredContent).toMatchObject({
      code: 'REWRITE_STRUCTURE_LIMIT',
      blockers: [
        {
          // The message names what was exceeded and by how much (#261).
          message:
            'Rewrite exceeds the supported file, operation, validation, or evidence limits: files 5001 of at most 5000, diagnostics 120 of at most 100',
          details: { files: 5_001, filesLimit: 5_000, diagnostics: 120, diagnosticsLimit: 100 },
        },
      ],
    });
    expect(JSON.stringify(output)).not.toContain('private');
    expect((output.structuredContent.blockers as Array<{ details: object }>)[0]!.details).toEqual({
      files: 5_001,
      filesLimit: 5_000,
      diagnostics: 120,
      diagnosticsLimit: 100,
    });
    const otherFailure = errorResult(
      new ServiceError('TRANSACTION_STALE', 'Private internal failure', { files: 1 }),
      'test',
    );
    expect(otherFailure.structuredContent).toMatchObject({
      blockers: [{ message: 'Rewrite could not be completed', details: {} }],
    });
  });

  it('keeps a short remedy string on a structure limit and drops any other text', () => {
    const remedy = 'Call hoi4.map_inspect and pass its baselineFingerprint as baselineFingerprint';
    const limit = { diagnostics: 120, diagnosticsLimit: 100 };
    expect(
      publicServiceErrorDetails(
        new ServiceError('TRANSACTION_STRUCTURE_LIMIT', 'x', { ...limit, remedy, note: 'private' }),
      ),
    ).toEqual({ ...limit, remedy });
    for (const bad of ['r'.repeat(401), 7])
      expect(
        publicServiceErrorDetails(
          new ServiceError('TRANSACTION_STRUCTURE_LIMIT', 'x', { ...limit, remedy: bad }),
        ),
      ).toEqual(limit);
    expect(
      publicServiceErrorDetails(new ServiceError('TRANSACTION_STALE', 'x', { remedy })),
    ).toEqual({});
  });

  it('reports rollback storage bounds without exposing journal paths or identities', () => {
    const output = errorResult(
      new ServiceError('TRANSACTION_JOURNAL_LIMIT', 'private', {
        requestedWorkBytes: 554_000_000,
        maximumBytes: 536_870_912,
        retainedBytes: 100,
        plannedJournalBytes: 200,
        absolutePath: '/private/journal',
        transactionId: 'private',
        files: -1,
      }),
      'test',
    );
    expect(output.structuredContent).toMatchObject({
      code: 'REWRITE_JOURNAL_LIMIT',
      blockers: [
        {
          details: {
            requestedWorkBytes: 554_000_000,
            maximumBytes: 536_870_912,
            retainedBytes: 100,
            plannedJournalBytes: 200,
          },
        },
      ],
    });
    expect(JSON.stringify(output)).not.toContain('private');
  });

  it('does not expose unknown exception messages or path-bearing causes', () => {
    const secretPath =
      process.platform === 'win32' ? 'C:\\Users\\secret\\workspace' : '/home/secret/workspace';
    const unknown = errorResult(new Error(`ENOENT opening ${secretPath}`), 'test');
    expect(unknown.structuredContent).toMatchObject({
      code: 'INTERNAL_ERROR',
      blockers: [
        { message: expect.stringContaining('Unexpected Error: ENOENT opening workspace') },
      ],
    });
    expect(JSON.stringify(unknown.structuredContent)).not.toContain(secretPath);

    const expected = errorResult(
      new ServiceError('EXPECTED_FAILURE', 'The requested artifact is unavailable', {
        cause: `ENOENT opening ${secretPath}`,
        relativePath: 'common/example.txt',
      }),
      'test',
    );
    expect(expected.structuredContent).toMatchObject({
      blockers: [
        {
          code: 'EXPECTED_FAILURE',
          details: { relativePath: 'common/example.txt' },
        },
      ],
    });
    expect(JSON.stringify(expected.structuredContent)).not.toContain(secretPath);
  });

  it('omits absent artifact sizes and distinguishes blocked service errors', () => {
    const success = emptyServiceResult('test', {});
    success.artifacts = [
      {
        uri: 'hoi4-artifact://test/fixture',
        name: 'fixture.json',
        mimeType: 'application/json',
      },
    ];
    expect(toolResult(success).content).toContainEqual({
      type: 'resource_link',
      uri: 'hoi4-artifact://test/fixture',
      name: 'fixture.json',
      mimeType: 'application/json',
    });

    const blocked = errorResult(new ServiceError('WRITE_BLOCKED', 'Write is blocked'), 'test');
    expect(blocked.structuredContent).toMatchObject({ status: 'blocked', code: 'WRITE_BLOCKED' });
    expect(blocked.isError).toBeUndefined();
  });

  it('keeps internal recovery identifiers out of public errors', () => {
    const failed = errorResult(
      new ServiceError('WRITE_FAILED', 'Write failed', {
        transactionId: 'txn_00000000-0000-4000-8000-000000000000',
        planHash: 'a'.repeat(64),
        rollbackStatus: 'available',
        safe: 'retained',
      }),
      'test',
    );
    expect(failed.structuredContent).toMatchObject({
      blockers: [{ details: { safe: 'retained' } }],
    });
    expect(JSON.stringify(failed.structuredContent)).not.toContain('txn_');
  });

  it('bounds inline source inventories and reports the complete count', () => {
    const result = emptyServiceResult('test', {});
    const files = Array.from(
      { length: MAX_INLINE_FILES_SCANNED + 20 },
      (_, index) => `common/generated/${index}.txt`,
    );
    setInlineFilesScanned(result, files);
    expect(result.filesScanned).toHaveLength(MAX_INLINE_FILES_SCANNED);
    expect(result.diagnostics[0]).toMatchObject({
      code: 'MCP_INLINE_FILES_TRUNCATED',
      details: { total: files.length, returned: MAX_INLINE_FILES_SCANNED },
    });
    result.diagnostics = [];
    expect(toolResult(result).structuredContent).toMatchObject({
      diagnostics: [{ code: 'MCP_INLINE_FILES_TRUNCATED' }],
    });
  });

  it('preserves the operation outcome with compact links when a response exceeds its byte budget', () => {
    const result = emptyServiceResult('test', { payload: 'x'.repeat(MAX_TOOL_RESULT_BYTES + 1) });
    result.artifacts = [
      {
        uri: 'hoi4-agent://workspace/test/artifact/fixture',
        name: 'complete.json',
        mimeType: 'application/json',
      },
    ];
    const bounded = toolResult(result);
    expect(bounded.structuredContent).toMatchObject({
      status: 'ok',
      code: 'OK',
      artifacts: [{ name: 'complete.json' }],
      diagnostics: [
        { code: 'MCP_RESPONSE_TRUNCATED', details: { maxBytes: MAX_TOOL_RESULT_BYTES } },
      ],
      blockers: [],
      data: {},
    });
    expect(Buffer.byteLength(JSON.stringify(bounded), 'utf8')).toBeLessThanOrEqual(
      MAX_TOOL_RESULT_BYTES,
    );
  });

  it('keeps the first changed files and every count when a large write is truncated', () => {
    // Issue 185: a map write that changed several hundred files answered changedFiles: [].
    const result = emptyServiceResult('test', { payload: 'x'.repeat(MAX_TOOL_RESULT_BYTES + 1) });
    const changed = Array.from(
      { length: 600 },
      (_, index) => `history/states/${index + 1}-AGENT_STATE.txt`,
    );
    result.changedFiles = changed;
    result.proposedFiles = changed;
    result.filesScanned = Array.from({ length: 3_000 }, (_, index) => `events/e${index}.txt`);
    const bounded = toolResult(result).structuredContent as {
      changedFiles: string[];
      proposedFiles: string[];
      diagnostics: Array<{ code: string; details?: Record<string, unknown> }>;
    };
    expect(bounded.changedFiles.length).toBeGreaterThan(50);
    expect(bounded.changedFiles).toEqual(changed.slice(0, bounded.changedFiles.length));
    expect(bounded.proposedFiles.length).toBeGreaterThan(0);
    expect(bounded.diagnostics[0]).toMatchObject({
      code: 'MCP_RESPONSE_TRUNCATED',
      details: {
        changedFilesTotal: 600,
        changedFilesShown: bounded.changedFiles.length,
        proposedFilesTotal: 600,
        filesScannedTotal: 3_000,
      },
    });
    expect(Buffer.byteLength(JSON.stringify(toolResult(result)), 'utf8')).toBeLessThanOrEqual(
      MAX_TOOL_RESULT_BYTES,
    );
  });

  it('retains compact operation data when other inline evidence exceeds the wire budget', () => {
    const result = emptyServiceResult('test', { scenarioId: 'meter_history', variantCount: 5 });
    result.diagnostics = Array.from({ length: 20 }, (_, index) => ({
      code: `GUI_${index}`,
      severity: 'error' as const,
      category: 'design' as const,
      message: 'm'.repeat(2_000),
      related: Array.from({ length: 3 }, (_, related) => ({
        path: `interface/${index}-${related}-${'p'.repeat(2_000)}.gui`,
        start: { line: 1, column: 1, offset: 0 },
        end: { line: 1, column: 2, offset: 1 },
      })),
    }));
    const output = toolResult(result);
    expect(output.structuredContent).toMatchObject({
      data: { scenarioId: 'meter_history', variantCount: 5 },
    });
    // The first diagnostics survive without their bulky related locations.
    const diagnostics = output.structuredContent.diagnostics as Array<Record<string, unknown>>;
    expect(diagnostics.slice(0, 2).map(({ code }) => code)).toEqual([
      'MCP_RESPONSE_TRUNCATED',
      'GUI_0',
    ]);
    expect(diagnostics.every(({ related }) => related === undefined)).toBe(true);
    expect(Buffer.byteLength(JSON.stringify(output), 'utf8')).toBeLessThanOrEqual(
      MAX_TOOL_RESULT_BYTES,
    );
  });

  it('bounds deep, cyclic, and non-finite unknown detail payloads without recursion failure', () => {
    const deep: Record<string, unknown> = {};
    let current = deep;
    for (let depth = 0; depth < 20_000; depth += 1) {
      const next: Record<string, unknown> = {};
      current.next = next;
      current = next;
    }
    const cyclic: Record<string, unknown> = {};
    cyclic.self = cyclic;

    for (const payload of [
      deep,
      cyclic,
      { value: Number.NaN },
      { value: Number.POSITIVE_INFINITY },
    ]) {
      const result = emptyServiceResult('test', { payload });
      const output = toolResult(result);
      expect(output.structuredContent).toMatchObject({
        status: 'ok',
        code: 'OK',
        diagnostics: [{ code: 'MCP_RESPONSE_TRUNCATED' }],
        data: {},
      });
      expect(Buffer.byteLength(JSON.stringify(output), 'utf8')).toBeLessThanOrEqual(
        MAX_TOOL_RESULT_BYTES,
      );
    }
  });

  it('measures the final MCP result without duplicating structured JSON into text', () => {
    const result = emptyServiceResult('test', { payload: 'x'.repeat(300_000) });
    const output = toolResult(result);
    expect(output.structuredContent).toMatchObject({ status: 'ok', code: 'OK' });
    expect(output.content[0]).toMatchObject({ type: 'text' });
    expect('text' in output.content[0]! ? output.content[0].text.length : 0).toBeLessThan(256);
    expect(Buffer.byteLength(JSON.stringify(output), 'utf8')).toBeLessThanOrEqual(
      MAX_TOOL_RESULT_BYTES,
    );
  });

  it('retains usable artifact links while bounding untrusted descriptions', () => {
    const result = emptyServiceResult('test', {});
    result.artifacts = [
      {
        uri: 'hoi4-agent://workspace/test/artifact/fixture',
        name: 'fixture.json',
        mimeType: 'application/json',
        description: 'd'.repeat(600_000),
      },
    ];
    const output = toolResult(result);
    expect(output.structuredContent).toMatchObject({
      status: 'ok',
      artifacts: [{ name: 'fixture.json' }],
    });
    const link = output.content.find((entry) => entry.type === 'resource_link');
    expect(link).toMatchObject({ type: 'resource_link', name: 'fixture.json' });
    expect(link !== undefined && 'description' in link ? link.description.length : 0).toBe(256);
    expect(Buffer.byteLength(JSON.stringify(output), 'utf8')).toBeLessThanOrEqual(
      MAX_TOOL_RESULT_BYTES,
    );
  });

  it('keeps a diagnostic-heavy render summary and its resource links within the inline budget', () => {
    const result = emptyServiceResult('test', { mode: 'summary', variantCount: 24 });
    result.diagnostics = Array.from({ length: 66 }, (_, index) => ({
      code: `GUI_CONTEXT_${index}`,
      severity: index % 11 === 0 ? ('error' as const) : ('warning' as const),
      category: 'rendering' as const,
      message: `Bounded synthetic GUI diagnostic ${index} ${'detail '.repeat(24)}`,
    }));
    result.artifacts = Array.from({ length: 24 }, (_, index) => ({
      uri: `hoi4-agent://workspace/test/artifact/${'a'.repeat(64)}/${'b'.repeat(64)}/render-${index}.json`,
      name: `render-${index}.json`,
      mimeType: 'application/json',
      description: `Review artifact ${index}`,
    }));
    result.validation = {
      passed: false,
      checks: Array.from({ length: 10 }, (_, index) => ({
        id: `check-${index}`,
        passed: index > 0,
        message: `Validation check ${index}`,
      })),
    };

    const output = toolResult(result);
    const structured = output.structuredContent as {
      data: Record<string, unknown>;
      diagnostics: Array<Record<string, unknown>>;
      artifacts: Array<Record<string, unknown>>;
      validation: { checks: Array<Record<string, unknown>> };
    };
    expect(structured.data).toEqual({ mode: 'summary', variantCount: 24 });
    expect(structured.diagnostics).toHaveLength(MAX_INLINE_DIAGNOSTICS);
    expect(structured.diagnostics[0]).toMatchObject({
      code: 'MCP_INLINE_COLLECTIONS_TRUNCATED',
      details: {
        collections: {
          diagnostics: { total: 66, limit: MAX_INLINE_DIAGNOSTICS - 1 },
          validationChecks: { total: 10, limit: MAX_INLINE_VALIDATION_CHECKS },
        },
      },
    });
    for (const index of [0, 11, 22, 33, 44, 55]) {
      expect(structured.diagnostics).toContainEqual(
        expect.objectContaining({ code: `GUI_CONTEXT_${index}`, severity: 'error' }),
      );
    }
    expect(structured.artifacts).toHaveLength(24);
    expect(structured.validation.checks).toHaveLength(MAX_INLINE_VALIDATION_CHECKS);
    expect(output.content.filter(({ type }) => type === 'resource_link')).toHaveLength(
      MAX_CONTENT_RESOURCE_LINKS,
    );
    expect(output.content[0]).toMatchObject({ type: 'text' });
    expect((output.content[0] as { text: string }).text).toContain(
      '"artifactsListedInStructuredContent":24',
    );
    expect(structured.artifacts.length).toBeLessThanOrEqual(MAX_INLINE_ARTIFACT_LINKS);
    expect(Buffer.byteLength(JSON.stringify(output), 'utf8')).toBeLessThanOrEqual(
      MAX_TOOL_RESULT_BYTES,
    );
  });

  it('shows images before reports in the few links beside the summary', () => {
    const result = emptyServiceResult('test', {});
    const names = ['a.svg', 'b.json', 'c.png', 'd.html', 'e.png'];
    const mime: Record<string, string> = {
      svg: 'image/svg+xml',
      json: 'application/json',
      png: 'image/png',
      html: 'text/html',
    };
    result.artifacts = [...names, ...Array.from({ length: 10 }, (_, i) => `f${i}.json`)].map(
      (name) => ({
        uri: `hoi4-agent://workspace/test/artifact/${'a'.repeat(64)}/${'b'.repeat(64)}/${name}`,
        name,
        mimeType: mime[name.split('.')[1]!]!,
      }),
    );
    const output = toolResult(result);
    const links = output.content.filter(({ type }) => type === 'resource_link');
    expect(links.map((link) => ('name' in link ? link.name : ''))).toEqual([
      'c.png',
      'e.png',
      'b.json',
      'f0.json',
      'f1.json',
      'f2.json',
      'f3.json',
      'f4.json',
    ]);
    expect(output.structuredContent).toMatchObject({ artifacts: expect.any(Array) });
    expect((output.structuredContent as { artifacts: unknown[] }).artifacts).toHaveLength(15);
  });

  it('leaves out passed checks that only report a problem not found', () => {
    const result = emptyServiceResult('test', {});
    result.validation = {
      passed: true,
      checks: [
        { id: 'a', passed: true, message: 'GUI_X not detected.' },
        { id: 'b', passed: true, message: 'GUI_Y detected 3 times as non-blocking findings.' },
        { id: 'c', passed: false, message: 'GUI_Z not detected.' },
      ],
    };
    const structured = toolResult(result).structuredContent as {
      validation: { checks: Array<{ id: string }> };
    };
    expect(structured.validation.checks.map(({ id }) => id)).toEqual(['b', 'c']);
  });
});
