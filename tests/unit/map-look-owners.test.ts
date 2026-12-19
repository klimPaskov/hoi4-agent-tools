import { describe, expect, it } from 'vitest';
import { renderLook } from '../../src/hoi4_agent_tools/map/look.js';

// A 4 by 2 map: provinces 1 and 2 are land in state 7, province 3 is sea.
function index(owner: string | undefined) {
  const state = { id: 7, provinces: [1, 2], owner };
  return {
    raster: { width: 4, height: 2, provinceIds: new Int32Array([1, 1, 2, 3, 1, 2, 2, 3]) },
    definitionsById: new Map([
      [1, { id: 1, type: 'land' }],
      [2, { id: 2, type: 'land' }],
      [3, { id: 3, type: 'sea' }],
    ]),
    states: [state],
    statesById: new Map([[7, state]]),
    regionsById: new Map(),
    stateForProvince: (id: number) => (id === 3 ? [] : [state]),
    regionForProvince: () => [],
  };
}

function input(owner: string | undefined) {
  return {
    index: index(owner),
    options: { tile: { x: 0, y: 0, width: 4, height: 2 }, look: { mode: 'political' } },
    mapRoots: [],
    scan: () => Promise.resolve([]),
  } as unknown as Parameters<typeof renderLook>[0];
}

describe('look render owners', () => {
  it('refuses political mode when no land province has an owner, instead of the terrain picture', async () => {
    await expect(renderLook(input(undefined))).rejects.toMatchObject({
      code: 'MAP_LOOK_NO_OWNERS',
      details: { landProvinces: 2, statesIndexed: 1 },
    });
  });
});
