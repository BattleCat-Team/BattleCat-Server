import test from "node:test";
import assert from "node:assert/strict";
import { deflateSync, inflateSync } from "node:zlib";
import { fillTransparency } from "../src/png.js";

const chunk = (type, data) => {
  const out = Buffer.alloc(data.length + 12);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, "latin1");
  data.copy(out, 8);
  return out;
};
const png = (width, height, colour, rows, extra = [], { depth = 8, interlaced = 0 } = {}) => {
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header.set([depth, colour, 0, 0, interlaced], 8);
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", header), ...extra, chunk("IDAT", deflateSync(Buffer.from(rows))), chunk("IEND", Buffer.alloc(0))]);
};
const pixels = picture => {
  const at = picture.indexOf("IDAT");
  return [...inflateSync(picture.subarray(at + 4, at + 4 + picture.readUInt32BE(at - 4)))];
};
const BACKGROUND = [10, 20, 30];

test("transparent pixels take the background, with every row filter", () => {
  // Unfiltered, each row is: opaque (100, 110, 120), clear black.
  const rows = [
    0, 100, 110, 120, 255, 0, 0, 0, 0,
    1, 100, 110, 120, 255, 156, 146, 136, 1,
    2, 0, 0, 0, 0, 0, 0, 0, 0,
    3, 50, 55, 60, 128, 206, 201, 196, 129,
    4, 0, 0, 0, 0, 0, 0, 0, 0,
  ];
  const filled = fillTransparency(png(2, 5, 6, rows), BACKGROUND);
  assert.equal(filled[25], 2, "RGB");
  assert.deepEqual(pixels(filled), Array(5).fill([0, 100, 110, 120, ...BACKGROUND]).flat());
});

test("half transparent, grey and palette pictures blend", () => {
  assert.deepEqual(pixels(fillTransparency(png(1, 1, 6, [0, 110, 120, 130, 51]), BACKGROUND)), [0, 30, 40, 50]);
  assert.deepEqual(pixels(fillTransparency(png(2, 1, 4, [0, 200, 255, 200, 0]), BACKGROUND)), [0, 200, 200, 200, ...BACKGROUND]);
  const palette = [chunk("PLTE", Buffer.from([1, 2, 3, 4, 5, 6])), chunk("tRNS", Buffer.from([0]))];
  assert.deepEqual(pixels(fillTransparency(png(2, 1, 3, [0, 0, 1], palette), BACKGROUND)), [0, ...BACKGROUND, 4, 5, 6]);
});

test("other pictures stay as they are, broken ones fail", () => {
  for (const picture of [png(1, 1, 2, [0, 1, 2, 3]), png(1, 1, 6, [0, 1, 2, 3, 4], [], { interlaced: 1 }), png(1, 1, 6, Array(9).fill(0), [], { depth: 16 }), png(4000, 1, 6, [0])])
    assert.equal(fillTransparency(picture, BACKGROUND), picture);
  assert.throws(() => fillTransparency(png(2, 2, 6, [0, 1, 2, 3, 4]), BACKGROUND));
  assert.throws(() => fillTransparency(png(1, 1, 6, Array(99).fill(0)), BACKGROUND));
});
