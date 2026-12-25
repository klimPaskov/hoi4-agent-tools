import { describe, expect, it } from 'vitest';
import {
  activeKnownMistakes,
  knownMistakeRules,
  type KnownMistakeRule,
} from '../../src/hoi4_agent_tools/reference/known-mistakes.js';

describe('the reviewed known-mistake list', () => {
  it('cites a source for every rule', () => {
    for (const rule of knownMistakeRules) {
      expect(rule.sources.length, rule.id).toBeGreaterThan(0);
      expect(rule.fix.length, rule.id).toBeGreaterThan(10);
    }
    expect(new Set(knownMistakeRules.map(({ id }) => id)).size).toBe(knownMistakeRules.length);
  });

  it('lists a surface only its own rules and keeps resolved rules out of use', () => {
    const resolved: KnownMistakeRule = {
      ...knownMistakeRules[0]!,
      id: 'old_engine_bug',
      status: 'resolved',
      resolution: { date: '2026-10-10', note: 'The game fixed this in a later patch.' },
    };
    const rules = [...knownMistakeRules, resolved];
    expect(activeKnownMistakes('gui', rules)).toEqual([]);
    expect(activeKnownMistakes('event').length).toBeGreaterThan(3);
    expect(activeKnownMistakes('decision').map(({ id }) => id)).toEqual([
      'temp_variable_scope_prefix',
      'scripted_arguments',
      'timed_flag_without_value',
    ]);
    expect(activeKnownMistakes(undefined, rules).some(({ id }) => id === 'old_engine_bug')).toBe(
      false,
    );
  });
});
