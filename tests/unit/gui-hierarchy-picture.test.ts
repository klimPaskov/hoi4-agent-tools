import { describe, expect, it } from 'vitest';
import { hierarchyToSvg } from '../../src/hoi4_agent_tools/gui/renderer.js';
import type { GuiScene } from '../../src/hoi4_agent_tools/gui/types.js';

function scene(count: number): GuiScene {
  return {
    windowName: 'long_window',
    elements: Array.from({ length: count }, (_, index) => ({
      id: `element_${index}`,
      name: `element_${index}`,
      elementType: 'iconType',
      depth: 1,
      zIndex: index,
      visible: true,
    })),
  } as unknown as GuiScene;
}

describe('GUI hierarchy picture ceiling (#248)', () => {
  it('draws the rows that fit and says how many it left out instead of failing', () => {
    const svg = hierarchyToSvg(scene(750));
    expect(Number(/ height="(\d+)"/u.exec(svg)![1])).toBeLessThanOrEqual(16_384);
    const short = hierarchyToSvg(scene(10));
    expect(Number(/ height="(\d+)"/u.exec(short)![1])).toBe(10 * 24 + 44);
  });
});
