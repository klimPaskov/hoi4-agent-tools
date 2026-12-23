import sharp from 'sharp';
import { describe, expect, it } from 'vitest';
import { inlinePicture } from '../../src/hoi4_agent_tools/core/inline-picture.js';
import { setInlineImages, toolResult } from '../../src/hoi4_agent_tools/core/operation-result.js';
import { emptyServiceResult } from '../../src/hoi4_agent_tools/core/result.js';

const sizeOf = async (data: string) => {
  const { width, height } = await sharp(Buffer.from(data, 'base64')).metadata();
  return [width, height];
};

describe('pictures in an answer', () => {
  it('sends a small picture as it is and scales a large one down', async () => {
    const small = await sharp({ create: { width: 90, height: 40, channels: 3, background: 'red' } })
      .png()
      .toBuffer();
    expect((await inlinePicture(small)).data).toBe(small.toString('base64'));
    const large = await sharp({
      create: { width: 5600, height: 2000, channels: 3, background: 'blue' },
    })
      .png()
      .toBuffer();
    expect(await sizeOf((await inlinePicture(large)).data)).toEqual([1400, 500]);
  });

  it('cuts out the changed part of a map, inside its edges', async () => {
    // The picture shows a map of 200 pixels at double size.
    const map = await sharp({ create: { width: 400, height: 200, channels: 3, background: 'red' } })
      .png()
      .toBuffer();
    const region = { minX: 5, minY: 20, maxX: 24, maxY: 39 };
    const picture = await inlinePicture(map, { region, width: 200, margin: 10 });
    expect(await sizeOf(picture.data)).toEqual([70, 80]);
  });

  it('puts the pictures of a result behind its links', () => {
    const result = emptyServiceResult('test', {});
    setInlineImages(result, [{ data: 'AAAA', mimeType: 'image/png' }]);
    expect(toolResult(result).content.at(-1)).toEqual({
      type: 'image',
      data: 'AAAA',
      mimeType: 'image/png',
    });
  });
});
