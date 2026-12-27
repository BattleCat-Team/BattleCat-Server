"use strict";
// Proxy list (sent unrequested on the proxy-list port): a version control frame, then a
// message with a SHA-256 of the entries, the host string table and two entries
// (host index, port, proxy ID, kind, region): kind 0 = main port, kind 1 = ping port.
// The HUD names the region of the proxy ID in the world's location (S3 1e31b40), so each region of a regional
// game server gets a ping entry with its own ID. Region 0 shows no name.
const { createHash } = require("node:crypto");
const { varint, frame } = require("./wire.cjs");

const LIST_VERSION = 0x418;

/// The region names S3 knows, in the order of its numbers from 1.
const REGIONS = [
  ["US-West", "NA-West"], ["US-Central", "NA-Central"], ["US-East", "NA-East"], ["SA"], ["EU"], ["ME"], ["Asia"], ["AUS", "OCE"], ["AFR"],
];
/// Regional proxy IDs start here; the main server keeps its own.
const REGION_PROXY_IDS = 100;

/// The game's number for a region code such as "US-East", or 0 if it has no name for it.
function regionNumber(code) {
  return REGIONS.findIndex(names => names.some(name => name.toLowerCase() === code.toLowerCase())) + 1;
}

/// The proxy ID that makes the HUD show a regional game server's region.
function regionProxyId(code) {
  const region = regionNumber(code);
  return region ? REGION_PROXY_IDS + region : 0;
}

function proxyList({ publicAddress, proxyPort, pingPort, proxyId, extensions }) {
  const host = Buffer.from(publicAddress);
  const local = extensions ? regionNumber(extensions.localRegion) : 0;
  // A client keeps its list, so it holds every region from the start.
  const regions = extensions ? REGIONS.map((_, index) => [pingPort, REGION_PROXY_IDS + index + 1, 1, index + 1]) : [];
  const rows = [[proxyPort, proxyId, 0, local], [pingPort, proxyId, 1, local], ...regions];
  const entries = Buffer.concat([varint(rows.length), ...rows.flatMap(row => [0, ...row].map(varint))]);
  const body = Buffer.concat([createHash("sha256").update(entries).digest(), varint(1), varint(host.length), host, entries]);
  return Buffer.concat([
    frame(Buffer.concat([varint(3), varint(LIST_VERSION)]), true),
    frame(Buffer.concat([varint(0), body])),
  ]);
}

module.exports = { proxyList, regionProxyId };
