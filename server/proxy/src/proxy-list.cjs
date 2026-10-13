"use strict";
// Proxy list (sent unrequested on the proxy-list port): a version control frame, then a
// message with a SHA-256 of the entries, the host string table and two entries
// (host index, port, proxy ID, kind, options): kind 0 = main port, kind 1 = ping port.
const { createHash } = require("node:crypto");
const { varint, frame } = require("./wire.cjs");

const LIST_VERSION = 0x418;

function proxyList({ publicAddress, proxyPort, pingPort, proxyId }) {
  const host = Buffer.from(publicAddress);
  const entries = Buffer.concat([
    varint(2),
    ...[0, 1].flatMap((kind) => [varint(0), varint(kind === 1 ? pingPort : proxyPort), varint(proxyId), varint(kind), varint(0)]),
  ]);
  const body = Buffer.concat([createHash("sha256").update(entries).digest(), varint(1), varint(host.length), host, entries]);
  return Buffer.concat([
    frame(Buffer.concat([varint(3), varint(LIST_VERSION)]), true),
    frame(Buffer.concat([varint(0), body])),
  ]);
}

module.exports = { proxyList };
