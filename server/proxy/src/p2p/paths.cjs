"use strict";
// Paths between a hosting player's PC and another player's: opened (both PCs start punching), used by a
// match, moved to the relay when no direct route works, and closed.
const { randomBytes } = require("node:crypto");
const net = require("node:net");

const HOST = 0, MEMBER = 1;

const privateNetwork = new net.BlockList();
for (const [address, prefix] of [["10.0.0.0", 8], ["172.16.0.0", 12], ["192.168.0.0", 16], ["169.254.0.0", 16],
  ["127.0.0.0", 8], ["100.64.0.0", 10]]) privateNetwork.addSubnet(address, prefix);
const ipOf = endpoint => endpoint.slice(0, endpoint.lastIndexOf(":"));
const isPrivate = endpoint => privateNetwork.check(ipOf(endpoint));

/// The addresses `peer` may be reached at by `other`. Addresses inside a home network are told only to
/// players behind the same public address.
function candidates(peer, other) {
  // A server behind a tunnel sees every player at the tunnel's own address, which says nothing.
  const origins = ({ addresses }) => {
    const known = addresses.filter(endpoint => !isPrivate(endpoint));
    return new Set((known.length ? known : addresses).map(ipOf));
  };
  const seenFrom = origins(other);
  const together = [...origins(peer)].some(ip => seenFrom.has(ip));
  const offered = together ? [...peer.local, ...peer.addresses] : peer.addresses.filter(endpoint => !isPrivate(endpoint));
  return [...new Set(offered)].slice(0, 8);
}

class Paths {
  constructor({ datagrams, log = () => {} }) {
    this.datagrams = datagrams;
    this.log = log;
    this.open = new Map();
  }

  create(host, member) {
    const id = randomBytes(8), name = id.toString("hex");
    const path = { id, name, key: randomBytes(32), host, member, state: "probing", rtt: null, relay: false, used: null, listeners: new Set() };
    this.open.set(name, path);
    for (const peer of [host, member]) peer.paths.add(path);
    const key = path.key.toString("hex");
    host.send({ t: "open", path: name, key, role: "host", remote: candidates(member, host) });
    member.send({ t: "open", path: name, key, role: "member", remote: candidates(host, member) });
    return path;
  }

  /// Carries the match's game traffic from now on.
  use(path, match) {
    path.used = match;
    for (const peer of [path.host, path.member]) peer.send({ t: "use", path: path.name, match });
  }

  /// Both PCs may reach each other through this server. False when the relay has no place left.
  relayThrough(path) {
    if (path.relay) return true;
    if (!this.datagrams.allow(path.id, path.key)) return false;
    path.relay = true;
    for (const peer of [path.host, path.member]) peer.send({ t: "relay", path: path.name });
    this.log("peer-path-relayed", { path: path.name, host: path.host.name, member: path.member.name });
    return true;
  }

  /// One PC's view of a path: direct, relay or lost. Either side's round trip proves both directions.
  report(peer, { path: name, state, rtt }) {
    const path = this.open.get(name);
    if (!path || (path.host !== peer && path.member !== peer) || !["direct", "relay", "lost"].includes(state)) return;
    const changed = path.state !== state;
    path.state = state;
    if (Number.isFinite(rtt) && rtt >= 0) path.rtt = Math.min(rtt, 60000);
    if (changed) this.log("peer-path", { path: name, state, rtt: path.rtt, by: path.host === peer ? "host" : "member",
      host: path.host.name, member: path.member.name });
    for (const listener of [...path.listeners]) listener(path, peer);
  }

  close(path) {
    if (!this.open.delete(path.name)) return;
    for (const peer of [path.host, path.member]) {
      peer.paths.delete(path);
      peer.send({ t: "close", path: path.name });
    }
    this.datagrams.revoke(path.id);
    path.listeners.clear();
  }

  snapshot() {
    return [...this.open.values()].map(({ name, host, member, state, rtt, relay, used }) =>
      ({ path: name, host: host.name, member: member.name, state, rtt, relay, match: used }));
  }
}

module.exports = { Paths, candidates, HOST, MEMBER };
