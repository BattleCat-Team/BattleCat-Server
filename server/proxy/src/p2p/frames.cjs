"use strict";
// Datagrams between players' PCs and to this server (server/gameserver/src/peer/frames.rs):
//   probe  0x21 path(8) kind(1) role(1) transaction(8) mac(16)
//   data   0x22 path(8) payload
//   bind   0x23 path(8) role(1) counter(8) mac(16)   asks the relay to send the path's data here
//   bound  0x24 path(8) role(1)                      the relay's answer
// The MAC is the first 16 bytes of HMAC-SHA256 over everything before it, keyed per path. STUN messages
// (RFC 8489) start with two zero bits and 0x00 or 0x01, so the first byte tells them apart.
const { createHmac, timingSafeEqual } = require("node:crypto");

const DATA = 0x22, BIND = 0x23, BOUND = 0x24;
const HEADER = 9, MAC = 16, BIND_LENGTH = HEADER + 1 + 8 + MAC;
const STUN_COOKIE = 0x2112a442;

const mac = (key, bytes) => createHmac("sha256", key).update(bytes).digest().subarray(0, MAC);

function bindFrame(path, key, role, counter) {
  const frame = Buffer.alloc(BIND_LENGTH);
  frame[0] = BIND;
  path.copy(frame, 1);
  frame[HEADER] = role;
  frame.writeBigUInt64BE(BigInt(counter), HEADER + 1);
  mac(key, frame.subarray(0, BIND_LENGTH - MAC)).copy(frame, BIND_LENGTH - MAC);
  return frame;
}

/// A bind frame's role and counter, or null when it is malformed or not signed with `key`.
function readBind(frame, key) {
  if (frame.length !== BIND_LENGTH || frame[0] !== BIND || frame[HEADER] > 1) return null;
  const signed = BIND_LENGTH - MAC;
  if (!timingSafeEqual(mac(key, frame.subarray(0, signed)), frame.subarray(signed))) return null;
  return { role: frame[HEADER], counter: frame.readBigUInt64BE(HEADER + 1) };
}

function boundFrame(path, role) {
  return Buffer.concat([Buffer.from([BOUND]), path, Buffer.from([role])]);
}

/// Answers a STUN binding request with the sender's public IPv4 address; null for anything else.
function stunAnswer(message, { address, port }) {
  if (message.length < 20 || message.readUInt16BE(0) !== 1 || message.readUInt32BE(4) !== STUN_COOKIE ||
      message.readUInt16BE(2) !== message.length - 20) return null;
  const octets = address.replace(/^::ffff:/iu, "").split(".").map(Number);
  if (octets.length !== 4) return null;
  const answer = Buffer.alloc(32);
  answer.writeUInt16BE(0x0101, 0);
  answer.writeUInt16BE(12, 2);
  message.copy(answer, 4, 4, 20);
  answer.writeUInt16BE(0x0020, 20); // XOR-MAPPED-ADDRESS
  answer.writeUInt16BE(8, 22);
  answer.writeUInt16BE(1, 24); // IPv4
  answer.writeUInt16BE(port ^ (STUN_COOKIE >>> 16), 26);
  answer.writeUInt32BE((Buffer.from(octets).readUInt32BE(0) ^ STUN_COOKIE) >>> 0, 28);
  return answer;
}

module.exports = { DATA, BIND, HEADER, bindFrame, readBind, boundFrame, stunAnswer };
