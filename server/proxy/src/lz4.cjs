"use strict";
function lz4Literal(data) {
  const prefix = [Math.min(data.length, 15) << 4];
  if (data.length >= 15) {
    let n = data.length - 15;
    while (n >= 255) {
      prefix.push(255);
      n -= 255;
    }
    prefix.push(n);
  }
  const block = Buffer.concat([Buffer.from(prefix), data]);
  const head = Buffer.alloc(2);
  head.writeUInt16LE(block.length);
  return Buffer.concat([head, block]);
}
function lz4Decode(data, history = Buffer.alloc(0), scratch = null) {
  const out = scratch && scratch.length >= 65536 ? scratch : Buffer.allocUnsafe(65536);
  let i = 0,
    j = 0;
  while (i < data.length) {
    const token = data[i++];
    let n = token >>> 4;
    if (n === 15) {
      let b;
      do {
        if (i >= data.length) throw Error("LZ4 literal length");
        b = data[i++];
        n += b;
      } while (b === 255);
    }
    if (i + n > data.length || j + n > out.length)
      throw Error("LZ4 literals out of bounds");
    data.copy(out, j, i, i + n);
    i += n;
    j += n;
    if (i === data.length) break;
    if (i + 2 > data.length) throw Error("LZ4 offset");
    const offset = data.readUInt16LE(i);
    i += 2;
    n = (token & 15) + 4;
    if ((token & 15) === 15) {
      let b;
      do {
        if (i >= data.length) throw Error("LZ4 match length");
        b = data[i++];
        n += b;
      } while (b === 255);
    }
    if (!offset || offset > history.length + j || j + n > out.length)
      throw Error("LZ4 match out of bounds");
    for (let k = 0; k < n; k++) {
      const source = j - offset;
      out[j] = source < 0 ? history[history.length + source] : out[source];
      j++;
    }
  }
  return Buffer.from(out.subarray(0, j));
}
module.exports = { lz4Literal, lz4Decode };
