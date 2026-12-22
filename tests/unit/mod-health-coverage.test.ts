import { describe, expect, it } from 'vitest';
import { healthCoverageCheck } from '../../src/hoi4_agent_tools/reference/operations.js';

describe('mod_health coverage', () => {
  it('fails a pass that checked only part of the mod and names what it skipped', () => {
    const check = healthCoverageCheck([
      { check: 'error_log', status: 'ran' },
      {
        check: 'script',
        status: 'partial',
        note: 'Checked 397 of 1499 script files, within the time budget',
      },
      { check: 'assets', status: 'skipped' },
    ]);
    expect(check).toMatchObject({ id: 'mod-health-coverage', passed: false });
    expect(check?.message).toContain('script partial (Checked 397 of 1499');
  });

  it('adds nothing when every audit ran or was not asked for', () => {
    expect(
      healthCoverageCheck([
        { check: 'script', status: 'ran' },
        { check: 'assets', status: 'skipped' },
      ]),
    ).toBeUndefined();
  });
});
