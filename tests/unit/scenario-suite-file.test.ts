import { describe, expect, it } from 'vitest';
import type { ServiceError } from '../../src/hoi4_agent_tools/core/result.js';
import { parseSuiteFile } from '../../src/hoi4_agent_tools/scenario-suite/service.js';

const suite = (assertions: unknown[]) => ({
  schemaVersion: '1.0',
  id: 'treasury',
  cases: [
    {
      id: 'charge_once',
      domain: 'mechanic',
      test: {
        id: 'charge_once',
        scenario: { schemaVersion: '1.0', id: 'charge_once', state: { treasury: 10 } },
        steps: [{ kind: 'effect', source: { kind: 'scripted_effect', id: 'charge' } }],
        assertions,
      },
    },
  ],
});

function refusal(text: string): ServiceError {
  try {
    parseSuiteFile('tests/suite.json', text);
  } catch (error) {
    return error as ServiceError;
  }
  throw new Error('The suite was accepted');
}

describe('scenario suite files (issue 371)', () => {
  it('names the case and field of a mistake instead of a raw parser error', () => {
    const error = refusal(JSON.stringify(suite([])));
    expect(error.code).toBe('INVALID_ARGUMENTS');
    expect(error.message).toContain('tests/suite.json');
    expect(error.message).toContain('case charge_once, cases.0.test.assertions');
    expect(error.message).not.toContain('Retry');
  });

  it('refuses a file that is not JSON', () => {
    expect(refusal('{ "cases": [')).toMatchObject({
      code: 'INVALID_ARGUMENTS',
      details: { issues: [{ field: '(file)' }] },
    });
  });

  it('reads a valid file, with or without a byte order mark', () => {
    const text = JSON.stringify(
      suite([{ id: 'left', kind: 'end_state', path: { key: 'treasury' }, expected: 5 }]),
    );
    expect(parseSuiteFile('tests/suite.json', text).cases).toHaveLength(1);
    expect(parseSuiteFile('tests/suite.json', `\uFEFF${text}`).cases).toHaveLength(1);
  });
});
