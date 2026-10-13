"use strict";
// Proxy wire format: varints, length-prefixed strings, and frames of
// varint(payload_length << 1 | control) followed by the payload (varint opcode and body).

function varint(value) {
  if (!Number.isSafeInteger(value) || value < 0) throw Error("Invalid integer");
  const out = [];
  do {
    const byte = value % 128;
    value = Math.floor(value / 128);
    out.push(byte | (value ? 128 : 0));
  } while (value);
  return Buffer.from(out);
}

function zigzag(value) {
  if (!Number.isSafeInteger(value) || value < -0x80000000 || value > 0x7fffffff) throw Error("Invalid int32");
  return varint(value >= 0 ? value * 2 : -value * 2 - 1);
}

function string(value) {
  const bytes = Buffer.from(value);
  return Buffer.concat([varint(bytes.length), bytes]);
}

/// Native UUID structs store the first three fields little-endian.
function nativeUuid(text) {
  if (typeof text !== "string" || !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu.test(text)) throw Error("Invalid UUID");
  const b = Buffer.from(text.replaceAll("-", ""), "hex");
  return Buffer.from([b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], ...b.subarray(8)]);
}

/// A native lease: token, remaining seconds and two flag words.
function lease(token, remaining) {
  return Buffer.concat([string(token), varint(remaining), varint(0), varint(0)]);
}

function frame(payload, control = false) {
  return Buffer.concat([varint(payload.length * 2 + (control ? 1 : 0)), payload]);
}

function packet(opcode, body = Buffer.alloc(0)) {
  return frame(Buffer.concat([varint(opcode), body]));
}

class Reader {
  constructor(data) {
    this.data = data;
    this.offset = 0;
  }

  number(max = 0xffffffff) {
    let value = 0;
    for (let n = 0; n < 8; n++) {
      if (this.offset >= this.data.length) throw Error("Truncated integer");
      const byte = this.data[this.offset++];
      value += (byte & 127) * 2 ** (7 * n);
      if (!Number.isSafeInteger(value) || value > max) throw Error("Integer bounds");
      if (!(byte & 128)) return value;
    }
    throw Error("Overlong integer");
  }

  bytes(length) {
    if (length < 0 || this.offset + length > this.data.length) throw Error("Truncated bytes");
    const bytes = this.data.subarray(this.offset, this.offset + length);
    this.offset += length;
    return bytes;
  }

  string(maxLength) {
    return this.bytes(this.number(maxLength)).toString("utf8");
  }

  rest() {
    return this.bytes(this.data.length - this.offset);
  }

  done() {
    if (this.offset !== this.data.length) throw Error("Trailing bytes");
  }
}

/// Splits complete frames off a buffer; a frame longer than maxLength is an error.
function splitFrames(buffer, maxLength) {
  const frames = [];
  let offset = 0;
  while (offset < buffer.length) {
    const reader = new Reader(buffer.subarray(offset));
    let header;
    try {
      header = reader.number(maxLength * 2 + 1);
    } catch (error) {
      if (error.message === "Truncated integer") break;
      throw Error("Frame exceeds the size limit");
    }
    const length = Math.floor(header / 2);
    if (reader.data.length - reader.offset < length) break;
    frames.push({ control: (header & 1) === 1, payload: reader.bytes(length) });
    offset += reader.offset;
  }
  return { frames, rest: buffer.subarray(offset) };
}

module.exports = { varint, zigzag, string, lease, frame, packet, nativeUuid, Reader, splitFrames };
