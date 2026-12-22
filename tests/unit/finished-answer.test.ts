import { afterEach, describe, expect, it, vi } from 'vitest';
import { z } from 'zod/v4';
import {
  checkFinishedAnswer,
  strictOperationResultSchema,
} from '../../src/hoi4_agent_tools/core/operation-result.js';

afterEach(() => vi.restoreAllMocks());

const schema = strictOperationResultSchema(z.object({ count: z.number() }).strict());
const answer = (data: unknown) => ({
  status: 'ok',
  code: 'DONE',
  workspaceId: 'test',
  validation: { passed: true },
  data,
});

describe('the check of a finished answer', () => {
  it('delivers an answer with an unknown field and names it in the log', () => {
    const log = vi.spyOn(process.stderr, 'write').mockReturnValue(true);
    checkFinishedAnswer('hoi4.example', schema, answer({ count: 1 }));
    expect(log).not.toHaveBeenCalled();
    checkFinishedAnswer('hoi4.example', schema, answer({ count: 1, extra: true }));
    expect(log).toHaveBeenCalledWith(expect.stringContaining('answer_schema_mismatch'));
  });

  it('still refuses an answer without the published envelope', () => {
    expect(() => checkFinishedAnswer('hoi4.example', schema, { data: { count: 1 } })).toThrow();
  });
});
