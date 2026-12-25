import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import { parseClausewitz } from '../../src/hoi4_agent_tools/core/source/index.js';
import { importFocusTrees } from '../../src/hoi4_agent_tools/focus/importer.js';
import { defaultFocusIcon } from '../../src/hoi4_agent_tools/focus/model.js';
import {
  resolveScriptedTitle,
  scriptedTextFallbacks,
} from '../../src/hoi4_agent_tools/focus/scripted-title.js';

function scanned(relativePath: string, content: string): ScannedFile {
  const bytes = Buffer.from(content, 'utf8');
  return {
    absolutePath: path.join('C:/fixture', relativePath),
    displayPath: `mod:${relativePath}`,
    relativePath,
    rootKind: 'mod',
    loadOrder: 0,
    size: bytes.length,
    modifiedMs: 0,
    sha256: sha256Bytes(bytes),
    bytes,
  };
}

describe('focus names that call scripted localisation', () => {
  const fallbacks = scriptedTextFallbacks([
    scanned(
      'common/scripted_localisation/names.txt',
      `defined_text = { name = my_focus_name
        text = { trigger = { has_global_flag = revealed } localization_key = name_true }
        text = { localization_key = name_public } }`,
    ),
  ]);
  const localised = (key: string) => (key === 'name_public' ? 'Public name' : undefined);

  it('draws the first text without a trigger', () => {
    expect(resolveScriptedTitle('[my_focus_name]', fallbacks, localised)).toEqual({
      text: 'Public name',
      chosen: ['my_focus_name'],
      unresolved: [],
    });
  });

  it('reports a call it cannot resolve', () => {
    expect(resolveScriptedTitle('[ROOT.GetName] rises', fallbacks, localised)).toEqual({
      text: '[ROOT.GetName] rises',
      chosen: [],
      unresolved: ['GetName'],
    });
  });
});

describe('dynamic icon blocks with one entry per sprite', () => {
  it('lists every entry and shows the one without a trigger', () => {
    const [plan] = importFocusTrees(
      parseClausewitz(
        Buffer.from(
          `focus_tree = { id = tree focus = { id = focus_a x = 0 y = 0 dynamic = yes
            icon = { GFX_focus_a = { has_global_flag = revealed } GFX_focus_b = yes } } }`,
        ),
        'mod:common/national_focus/tree.txt',
      ),
    ).plans;
    const icons = plan!.focuses[0]!.icons;
    expect(icons.map(({ sprite }) => sprite)).toEqual(['GFX_focus_a', 'GFX_focus_b']);
    expect(icons[0]).toMatchObject({ kind: 'dynamic' });
    const first = icons[0]!;
    expect(first.kind === 'dynamic' ? first.trigger?.text : '').toContain('revealed');
    expect(defaultFocusIcon(icons)?.sprite).toBe('GFX_focus_b');
  });
});
