import sharp from './lazy-native.js';
import type { ToolResultImage } from './operation-result.js';

/** The longest side of a picture carried in an answer; a model reads no more detail than this. */
const MAX_SIDE = 1400;
/** A PNG above this size goes as JPEG, so that maps and large windows stay cheap to send. */
const MAX_PNG_BYTES = 600 * 1024;

export interface PictureRegion {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

/**
 * A rendered PNG as an inline image, scaled down to what a model can read. The full picture stays
 * a linked artifact. `region` cuts out a part, in pixels of a picture `width` pixels wide.
 */
export async function inlinePicture(
  png: Uint8Array,
  cut?: { region: PictureRegion; width: number; margin: number },
  maxSide = MAX_SIDE,
): Promise<ToolResultImage> {
  let picture = sharp(png);
  const { width, height } = await picture.metadata();
  if (cut === undefined && Math.max(width, height) <= maxSide && png.length <= MAX_PNG_BYTES)
    return { data: Buffer.from(png).toString('base64'), mimeType: 'image/png' };
  if (cut !== undefined) {
    const scale = width / cut.width;
    const left = Math.max(0, Math.floor((cut.region.minX - cut.margin) * scale));
    const top = Math.max(0, Math.floor((cut.region.minY - cut.margin) * scale));
    const right = Math.min(width, Math.ceil((cut.region.maxX + 1 + cut.margin) * scale));
    const bottom = Math.min(height, Math.ceil((cut.region.maxY + 1 + cut.margin) * scale));
    if (right > left && bottom > top)
      picture = picture.extract({ left, top, width: right - left, height: bottom - top });
  }
  const scaled = await picture
    .resize({ width: maxSide, height: maxSide, fit: 'inside', withoutEnlargement: true })
    .png()
    .toBuffer();
  if (scaled.length <= MAX_PNG_BYTES)
    return { data: scaled.toString('base64'), mimeType: 'image/png' };
  const jpeg = await sharp(scaled)
    .flatten({ background: '#1e1e1e' })
    .jpeg({ quality: 85 })
    .toBuffer();
  return { data: jpeg.toString('base64'), mimeType: 'image/jpeg' };
}
