// Fills the transparent parts of a PNG, without an image library.
import { crc32, deflateSync, inflateSync } from "node:zlib";

const SIGNATURE = Buffer.from("89504e470d0a1a0a", "hex");
const MAX_SIDE = 1024;
/// Bytes per pixel of the 8-bit colour types: grey, RGB, palette, grey with alpha, RGBA.
const PIXEL_BYTES = { 0: 1, 2: 3, 3: 1, 4: 2, 6: 4 };

function* chunks(png) {
  for (let at = SIGNATURE.length; at + 12 <= png.length;) {
    const end = at + 8 + png.readUInt32BE(at);
    if (end + 4 > png.length) return;
    yield { type: png.toString("latin1", at + 4, at + 8), data: png.subarray(at + 8, end) };
    at = end + 4;
  }
}

function chunk(type, data) {
  const body = Buffer.concat([Buffer.from(type, "latin1"), data]);
  const out = Buffer.alloc(body.length + 8);
  out.writeUInt32BE(data.length, 0);
  body.copy(out, 4);
  out.writeUInt32BE(crc32(body), body.length + 4);
  return out;
}

function paeth(left, up, corner) {
  const estimate = left + up - corner;
  const [a, b, c] = [Math.abs(estimate - left), Math.abs(estimate - up), Math.abs(estimate - corner)];
  return a <= b && a <= c ? left : b <= c ? up : corner;
}

/// Undoes the row filters in place; each row keeps its leading filter byte.
function unfilter(rows, stride, step) {
  for (let start = 0; start < rows.length; start += stride) {
    const filter = rows[start];
    if (filter > 4) throw new Error("unknown PNG filter");
    for (let at = start + 1; at < start + stride; at++) {
      const left = at - step > start ? rows[at - step] : 0;
      const up = start ? rows[at - stride] : 0;
      const corner = start && at - step > start ? rows[at - stride - step] : 0;
      rows[at] += [0, left, up, (left + up) >> 1, paeth(left, up, corner)][filter];
    }
  }
}

/// `png` drawn on the RGB colour `background`. A picture without transparency, or of a rare kind (16-bit, interlaced),
/// comes back as it is.
export function fillTransparency(png, background) {
  const parts = { IDAT: [] };
  for (const { type, data } of chunks(png)) {
    if (type === "IDAT") parts.IDAT.push(data); else parts[type] ??= data;
  }
  const { IHDR: header, PLTE: palette, tRNS: paletteAlpha } = parts;
  if (header?.length !== 13) return png;
  const [width, height, depth, colour, interlaced] = [header.readUInt32BE(0), header.readUInt32BE(4), header[8], header[9], header[12]];
  const transparent = colour === 4 || colour === 6 || (colour === 3 && palette && paletteAlpha);
  if (!transparent || depth !== 8 || interlaced || !width || !height || width > MAX_SIDE || height > MAX_SIDE) return png;

  const step = PIXEL_BYTES[colour];
  const stride = 1 + width * step;
  const rows = inflateSync(Buffer.concat(parts.IDAT), { maxOutputLength: stride * height });
  if (rows.length !== stride * height) throw new Error("the PNG is cut off");
  unfilter(rows, stride, step);

  const out = Buffer.alloc((1 + width * 3) * height);
  let to = 0;
  for (let y = 0; y < height; y++) {
    to++;
    for (let x = 0; x < width; x++) {
      const at = y * stride + 1 + x * step;
      const [source, from] = colour === 3 ? [palette, rows[at] * 3] : [rows, at];
      const alpha = (colour === 3 ? paletteAlpha[rows[at]] ?? 255 : rows[at + step - 1]) / 255;
      for (let channel = 0; channel < 3; channel++) {
        const value = source[from + (colour === 4 ? 0 : channel)] ?? 0;
        out[to++] = Math.round(value * alpha + background[channel] * (1 - alpha));
      }
    }
  }
  const newHeader = Buffer.from(header);
  newHeader[9] = 2;
  return Buffer.concat([SIGNATURE, chunk("IHDR", newHeader), chunk("IDAT", deflateSync(out)), chunk("IEND", Buffer.alloc(0))]);
}
