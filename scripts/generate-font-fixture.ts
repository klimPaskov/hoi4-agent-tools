/**
 * Writes the two synthetic TrueType fonts of the shared font fixtures
 * (`engine/fixtures/fonts/`): `fixture_sans.ttf` (Latin letters and a digit) and
 * `fixture_han.ttf` (two CJK ideographs). Every outline is a project-owned polygon, so the files
 * carry no third-party glyph data. The Rust focus preview (`ab_glyph`) and the TypeScript window
 * renderer (`fontkit`) both read them.
 *
 * Run: `npx tsx scripts/generate-font-fixture.ts`. The output is deterministic.
 */
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';

type Contour = Array<[number, number]>;

interface GlyphSpec {
  codePoint?: number;
  advance: number;
  contours: Contour[];
}

interface FontSpec {
  family: string;
  glyphs: GlyphSpec[];
  /** Kerning pairs by code point, in font units. */
  kerning: Array<[number, number, number]>;
}

const UNITS_PER_EM = 1000;
const ASCENT = 800;
const DESCENT = -200;

const rect = (x0: number, y0: number, x1: number, y1: number): Contour => [
  [x0, y0],
  [x0, y1],
  [x1, y1],
  [x1, y0],
];

/** A rectangle ring: outer clockwise, inner counter-clockwise (TrueType winding). */
const ring = (x0: number, y0: number, x1: number, y1: number, t: number): Contour[] => [
  rect(x0, y0, x1, y1),
  [
    [x0 + t, y0 + t],
    [x1 - t, y0 + t],
    [x1 - t, y1 - t],
    [x0 + t, y1 - t],
  ],
];

const notdef: GlyphSpec = { advance: 500, contours: ring(50, 0, 450, 700, 50) };
const space: GlyphSpec = { codePoint: 0x20, advance: 250, contours: [] };

export const fixtureSans: FontSpec = {
  family: 'Fixture Sans',
  glyphs: [
    notdef,
    space,
    // A: a triangle.
    {
      codePoint: 0x41,
      advance: 600,
      contours: [
        [
          [20, 0],
          [300, 700],
          [580, 0],
        ],
      ],
    },
    // B: a block with a notch.
    {
      codePoint: 0x42,
      advance: 600,
      contours: [
        [
          [60, 0],
          [60, 700],
          [520, 700],
          [520, 400],
          [440, 350],
          [540, 300],
          [540, 0],
        ],
      ],
    },
    // H: two posts and a bar.
    {
      codePoint: 0x48,
      advance: 640,
      contours: [rect(60, 0, 160, 700), rect(480, 0, 580, 700), rect(160, 300, 480, 400)],
    },
    // I: a post.
    { codePoint: 0x49, advance: 260, contours: [rect(80, 0, 180, 700)] },
    // 1: a post with a flag.
    {
      codePoint: 0x31,
      advance: 500,
      contours: [
        [
          [200, 0],
          [200, 560],
          [100, 500],
          [100, 600],
          [300, 700],
          [300, 0],
        ],
      ],
    },
    // y: a descender, so a baseline shows.
    {
      codePoint: 0x79,
      advance: 500,
      contours: [
        [
          [40, 500],
          [140, 500],
          [250, 150],
          [360, 500],
          [460, 500],
          [250, -200],
          [150, -200],
          [200, -40],
        ],
      ],
    },
  ],
  kerning: [[0x41, 0x42, -60]],
};

export const fixtureHan: FontSpec = {
  family: 'Fixture Han',
  glyphs: [
    notdef,
    space,
    // 一: one bar.
    { codePoint: 0x4e00, advance: 1000, contours: [rect(80, 330, 920, 430)] },
    // 口: a ring.
    { codePoint: 0x53e3, advance: 1000, contours: ring(150, 0, 850, 700, 90) },
  ],
  kerning: [],
};

function u16(value: number): Buffer {
  const buffer = Buffer.alloc(2);
  buffer.writeUInt16BE(value & 0xffff);
  return buffer;
}

function i16(value: number): Buffer {
  const buffer = Buffer.alloc(2);
  buffer.writeInt16BE(value);
  return buffer;
}

function u32(value: number): Buffer {
  const buffer = Buffer.alloc(4);
  buffer.writeUInt32BE(value >>> 0);
  return buffer;
}

function pad4(buffer: Buffer): Buffer {
  return buffer.length % 4 === 0
    ? buffer
    : Buffer.concat([buffer, Buffer.alloc(4 - (buffer.length % 4))]);
}

function checksum(buffer: Buffer): number {
  const padded = pad4(buffer);
  let sum = 0;
  for (let offset = 0; offset < padded.length; offset += 4)
    sum = (sum + padded.readUInt32BE(offset)) >>> 0;
  return sum;
}

function glyphData(glyph: GlyphSpec): {
  bytes: Buffer;
  bounds: [number, number, number, number];
} {
  if (glyph.contours.length === 0) return { bytes: Buffer.alloc(0), bounds: [0, 0, 0, 0] };
  const points = glyph.contours.flat();
  const xs = points.map(([x]) => x);
  const ys = points.map(([, y]) => y);
  const bounds: [number, number, number, number] = [
    Math.min(...xs),
    Math.min(...ys),
    Math.max(...xs),
    Math.max(...ys),
  ];
  const endPoints: number[] = [];
  let count = 0;
  for (const contour of glyph.contours) {
    count += contour.length;
    endPoints.push(count - 1);
  }
  // Every point is on the curve; coordinates are 16-bit deltas.
  const flags = Buffer.alloc(points.length, 0x01);
  const deltas: Buffer[] = [];
  let previous = 0;
  for (const [x] of points) {
    deltas.push(i16(x - previous));
    previous = x;
  }
  previous = 0;
  for (const [, y] of points) {
    deltas.push(i16(y - previous));
    previous = y;
  }
  const bytes = Buffer.concat([
    i16(glyph.contours.length),
    ...bounds.map(i16),
    ...endPoints.map(u16),
    u16(0),
    flags,
    ...deltas,
  ]);
  return { bytes: pad4(bytes), bounds };
}

function nameTable(family: string): Buffer {
  const records: Array<[number, string]> = [
    [1, family],
    [2, 'Regular'],
    [4, family],
    [6, family.replaceAll(' ', '')],
  ];
  const strings = records.map(([, text]) => Buffer.from(text, 'utf16le').swap16());
  const header = [u16(0), u16(records.length), u16(6 + records.length * 12)];
  let offset = 0;
  const entries = records.map(([id], index) => {
    const entry = Buffer.concat([
      u16(3),
      u16(1),
      u16(0x409),
      u16(id),
      u16(strings[index]!.length),
      u16(offset),
    ]);
    offset += strings[index]!.length;
    return entry;
  });
  return Buffer.concat([...header, ...entries, ...strings]);
}

function cmapTable(glyphs: readonly GlyphSpec[]): Buffer {
  const mapped = glyphs
    .map((glyph, id) => ({ code: glyph.codePoint, id }))
    .filter((entry): entry is { code: number; id: number } => entry.code !== undefined)
    .sort((left, right) => left.code - right.code);
  // Format 4 with one segment per code point, then the 0xFFFF terminator.
  const segments = [
    ...mapped.map(({ code, id }) => ({ code, delta: id - code })),
    { code: 0xffff, delta: 1 },
  ];
  const segX2 = segments.length * 2;
  let searchRange = 2;
  let entrySelector = 0;
  while (searchRange * 2 <= segX2) {
    searchRange *= 2;
    entrySelector += 1;
  }
  const body = Buffer.concat([
    u16(segX2),
    u16(searchRange),
    u16(entrySelector),
    u16(segX2 - searchRange),
    ...segments.map(({ code }) => u16(code)),
    u16(0),
    ...segments.map(({ code }) => u16(code)),
    ...segments.map(({ delta }) => i16(((delta + 0x8000) & 0xffff) - 0x8000)),
    ...segments.map(() => u16(0)),
  ]);
  const subtable = Buffer.concat([u16(4), u16(14 + body.length), u16(0), body]);
  return Buffer.concat([u16(0), u16(1), u16(3), u16(1), u32(12), subtable]);
}

function kernTable(spec: FontSpec): Buffer | undefined {
  if (spec.kerning.length === 0) return undefined;
  const idOf = (code: number): number => spec.glyphs.findIndex((g) => g.codePoint === code);
  const pairs = spec.kerning
    .map(([left, right, value]) => ({ left: idOf(left), right: idOf(right), value }))
    .sort((a, b) => a.left - b.left || a.right - b.right);
  const n = pairs.length;
  let searchRange = 1;
  let entrySelector = 0;
  while (searchRange * 2 <= n) {
    searchRange *= 2;
    entrySelector += 1;
  }
  const subtable = Buffer.concat([
    u16(n),
    u16(searchRange * 6),
    u16(entrySelector),
    u16((n - searchRange) * 6),
    ...pairs.map(({ left, right, value }) => Buffer.concat([u16(left), u16(right), i16(value)])),
  ]);
  return Buffer.concat([u16(0), u16(1), u16(0), u16(6 + subtable.length), u16(1), subtable]);
}

export function buildFont(spec: FontSpec): Buffer {
  const glyphs = spec.glyphs.map(glyphData);
  const glyf = Buffer.concat(glyphs.map(({ bytes }) => bytes));
  const offsets: number[] = [0];
  for (const { bytes } of glyphs) offsets.push(offsets.at(-1)! + bytes.length);
  const loca = Buffer.concat(offsets.map(u32));
  const all = glyphs.filter((_, index) => spec.glyphs[index]!.contours.length > 0);
  const xMin = Math.min(...all.map(({ bounds }) => bounds[0]));
  const yMin = Math.min(...all.map(({ bounds }) => bounds[1]));
  const xMax = Math.max(...all.map(({ bounds }) => bounds[2]));
  const yMax = Math.max(...all.map(({ bounds }) => bounds[3]));
  const maxPoints = Math.max(...spec.glyphs.map((g) => g.contours.flat().length));
  const maxContours = Math.max(...spec.glyphs.map((g) => g.contours.length));
  const maxAdvance = Math.max(...spec.glyphs.map((g) => g.advance));
  const head = Buffer.concat([
    u32(0x00010000),
    u32(0x00010000),
    u32(0), // checkSumAdjustment, set below
    u32(0x5f0f3cf5),
    u16(0x000b),
    u16(UNITS_PER_EM),
    u32(0),
    u32(0),
    u32(0),
    u32(0),
    i16(xMin),
    i16(yMin),
    i16(xMax),
    i16(yMax),
    u16(0),
    u16(8),
    i16(2),
    i16(1), // long loca
    i16(0),
  ]);
  const hhea = Buffer.concat([
    u32(0x00010000),
    i16(ASCENT),
    i16(DESCENT),
    i16(0),
    u16(maxAdvance),
    i16(xMin),
    i16(0),
    i16(xMax),
    i16(1),
    i16(0),
    i16(0),
    i16(0),
    i16(0),
    i16(0),
    i16(0),
    i16(0),
    u16(spec.glyphs.length),
  ]);
  const maxp = Buffer.concat([
    u32(0x00010000),
    u16(spec.glyphs.length),
    u16(maxPoints),
    u16(maxContours),
    u16(0),
    u16(0),
    u16(2),
    u16(0),
    u16(0),
    u16(0),
    u16(0),
    u16(0),
    u16(0),
    u16(0),
  ]);
  const hmtx = Buffer.concat(
    spec.glyphs.flatMap((glyph, index) => [u16(glyph.advance), i16(glyphs[index]!.bounds[0])]),
  );
  const codePoints = spec.glyphs
    .map((g) => g.codePoint)
    .filter((c): c is number => c !== undefined);
  const os2 = Buffer.concat([
    u16(4),
    i16(Math.round(maxAdvance / 2)),
    u16(400),
    u16(5),
    u16(0),
    ...Array.from({ length: 10 }, () => i16(0)),
    i16(0),
    Buffer.alloc(10),
    u32(0),
    u32(0),
    u32(0),
    u32(0),
    Buffer.from('NONE', 'latin1'),
    u16(0x40),
    u16(Math.min(...codePoints)),
    u16(Math.min(0xffff, Math.max(...codePoints))),
    i16(ASCENT),
    i16(DESCENT),
    i16(0),
    u16(ASCENT),
    u16(-DESCENT),
    u32(1),
    u32(0),
    i16(500),
    i16(700),
    u16(0),
    u16(0x20),
    u16(0),
  ]);
  const post = Buffer.concat([
    u32(0x00030000),
    u32(0),
    i16(-100),
    i16(50),
    u32(0),
    u32(0),
    u32(0),
    u32(0),
    u32(0),
  ]);
  const kern = kernTable(spec);
  const tables: Array<[string, Buffer]> = [
    ['OS/2', os2],
    ['cmap', cmapTable(spec.glyphs)],
    ['glyf', glyf],
    ['head', head],
    ['hhea', hhea],
    ['hmtx', hmtx],
    ...(kern === undefined ? [] : ([['kern', kern]] as Array<[string, Buffer]>)),
    ['loca', loca],
    ['maxp', maxp],
    ['name', nameTable(spec.family)],
    ['post', post],
  ];
  let searchRange = 1;
  let entrySelector = 0;
  while (searchRange * 2 <= tables.length) {
    searchRange *= 2;
    entrySelector += 1;
  }
  const directory: Buffer[] = [
    u32(0x00010000),
    u16(tables.length),
    u16(searchRange * 16),
    u16(entrySelector),
    u16(tables.length * 16 - searchRange * 16),
  ];
  let offset = 12 + tables.length * 16;
  const bodies: Buffer[] = [];
  let headOffset = 0;
  for (const [tag, data] of tables) {
    directory.push(Buffer.from(tag, 'latin1'), u32(checksum(data)), u32(offset), u32(data.length));
    if (tag === 'head') headOffset = offset;
    const padded = pad4(data);
    bodies.push(padded);
    offset += padded.length;
  }
  const font = Buffer.concat([...directory, ...bodies]);
  font.writeUInt32BE((0xb1b0afba - checksum(font)) >>> 0, headOffset + 8);
  return font;
}

if (process.argv[1] !== undefined && import.meta.filename === path.resolve(process.argv[1])) {
  const output = path.resolve(import.meta.dirname, '..', 'engine', 'fixtures', 'fonts');
  await mkdir(output, { recursive: true });
  await writeFile(path.join(output, 'fixture_sans.ttf'), buildFont(fixtureSans));
  await writeFile(path.join(output, 'fixture_han.ttf'), buildFont(fixtureHan));
}
