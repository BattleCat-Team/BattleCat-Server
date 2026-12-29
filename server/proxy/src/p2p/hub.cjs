"use strict";
// The control links of the players' PCs. Each running game has one: its peer program connects here over TLS,
// proves who plays with the launcher's session, and exchanges one JSON object per line.
const fs = require("node:fs");
const net = require("node:net");
const tls = require("node:tls");
const { randomBytes, timingSafeEqual } = require("node:crypto");
const { Datagrams } = require("./datagrams.cjs");
const { Paths } = require("./paths.cjs");
const { Hosts } = require("./hosts.cjs");
const { Gateway } = require("./gateway.cjs");
const { XpGuard } = require("./xp-guard.cjs");

const PROTOCOL = 1;
const MAX_LINE = 1 << 20;
const MAX_UNSENT = 8 << 20;
const HELLO_MS = 10_000;
const SILENT_MS = 15_000;
/// A peer whose link broke keeps its place (and a match it hosts) while it reconnects.
const RESUME_MS = 60_000;
const ENDPOINT = /^(?:\d{1,3}\.){3}\d{1,3}:\d{1,5}$/u;
const NATS = ["open", "cone", "unknown", "symmetric", "blocked"];
/// Rules every world follows, whoever hosts it: the server.ini settings a game server reads at its start.
const RULES = ["XD_GAMESERVER_MAP", "XD_GAMESERVER_WORLD", "XD_GAMESERVER_RUNTIME_DELAY_MS", "XD_GAMESERVER_PRACTICE_SESSION_MINUTES",
  "XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "XD_GAMESERVER_PRACTICE_ZOMBIE_HORDE", "XD_GAMESERVER_PRACTICE_ABILITY_BOTS", "XD_GAMESERVER_TICK_RATE", "XD_GAMESERVER_HIT_CHECKS",
  "XD_GAMESERVER_NOCLIP_LOCK",
  "XD_MATCH_BOTS", "XD_MATCH_BOT_XP_MULTIPLIER", "XD_COLLISION_IMPROVEMENTS", "XD_LAG_COMPENSATION", "XD_NETCODE_DEBUG"];

const port = value => Number.isInteger(value) && value > 0 && value < 65536;
function validEndpoint(text, allowLoopback = false) {
  if (typeof text !== "string" || !ENDPOINT.test(text)) return false;
  const colon = text.lastIndexOf(":");
  const ip = text.slice(0, colon);
  const p = Number(text.slice(colon + 1));
  if (!net.isIPv4(ip) || !port(p)) return false;
  const first = Number(ip.split(".")[0]);
  // Reject unspecified (0.x), multicast/reserved (224..255.x), and loopback (127.x) for remote peers.
  return first !== 0 && first < 224 && (allowLoopback || first !== 127);
}
const endpoints = (value, allowLoopback = false) =>
  (Array.isArray(value) ? value : []).filter(text => validEndpoint(text, allowLoopback)).slice(0, 4);

/// One running game: its player, its PC's connectivity and the matches it hosts.
class Peer {
  constructor(account, hello, clock) {
    Object.assign(this, { profile: account.profile, name: account.name, build: hello.build,
      gamePort: hello.gamePort, tunnelPort: hello.tunnelPort, allowHosting: hello.allowHosting === true,
      resume: randomBytes(16).toString("hex"), clock, link: null, heardAt: clock(), lostAt: null, latency: 0,
      admissions: new Map(), watches: new Map(), paths: new Set(), hosting: new Set(), ended: new Map(), maps: new Set() });
    this.connectivity(hello.net);
    this.hasMaps(hello.maps);
  }

  get connected() { return this.link !== null; }

  connectivity(netInfo) {
    const remote = this.link?.remoteAddress?.replace(/^::ffff:/u, "") ?? "";
    const allowLoopback = !this.link || remote === "127.0.0.1" || remote === "::1";
    this.nat = NATS.includes(netInfo?.nat) ? netInfo.nat : "unknown";
    this.addresses = endpoints(netInfo?.addresses, allowLoopback);
    this.local = endpoints(netInfo?.local, allowLoopback);
  }

  hasMaps(maps) { this.maps = new Set((Array.isArray(maps) ? maps : []).filter(map => typeof map === "string").slice(0, 256)); }

  send(message) {
    if (!this.link || this.link.destroyed) return;
    if (this.link.writableLength > MAX_UNSENT) this.link.destroy();
    else this.link.write(`${JSON.stringify(message)}\n`);
  }
}

class Hub {
  constructor({ settings, state, authority, run, log = () => {}, clock = Date.now, backend, hosts = {} }) {
    Object.assign(this, { settings, state, authority, log, clock });
    this.peers = new Map();
    this.datagrams = new Datagrams({ ...settings.p2p, host: settings.listenAddress, log, clock });
    this.paths = new Paths({ datagrams: this.datagrams, log });
    this.hosts = new Hosts({ peers: this.peers, paths: this.paths, guard: new XpGuard({ limits: settings.p2p.xpLimits, clock }),
      grant: line => this.gateway.backend(line), log, clock, ...hosts });
    this.gateway = new Gateway({ state, settings, hosts: this.hosts, run, log, ...(backend ? { backend } : {}) });
    this.links = new Set();
  }

  async listen() {
    const { p2p, listenAddress } = this.settings;
    // The launcher already trusts the backend's certificate, so the peer program is given the same key.
    this.server = tls.createServer({ cert: fs.readFileSync(p2p.tlsCert), key: fs.readFileSync(p2p.tlsKey), minVersion: "TLSv1.2" },
      socket => this.accept(socket));
    this.server.on("tlsClientError", error => this.log("peer-tls-error", { code: error.code }));
    const [datagramPort] = await this.datagrams.listen();
    await new Promise((resolve, reject) => {
      this.server.once("error", reject);
      this.server.listen(p2p.port || datagramPort, listenAddress, resolve);
    });
    this.timer = setInterval(() => this.prune(), 1000).unref();
    this.log("peer-hub-listening", { port: this.port, relay: p2p.relay, maxRelayed: p2p.maxRelayed });
    return this.port;
  }

  get port() { return this.server.address().port; }

  accept(socket) {
    if (this.links.size >= this.settings.maxConnections) { socket.destroy(); return; }
    this.links.add(socket);
    socket.setNoDelay(true);
    const remote = socket.remoteAddress;
    const link = { socket, peer: null, buffered: [], length: 0 };
    const timer = setTimeout(() => { if (!link.peer) socket.destroy(); }, HELLO_MS).unref();
    socket.on("error", () => socket.destroy());
    socket.on("close", () => {
      clearTimeout(timer);
      this.links.delete(socket);
      if (link.peer?.link === socket) this.unlinked(link.peer);
    });
    socket.on("data", chunk => {
      for (let start = 0; start < chunk.length;) {
        const end = chunk.indexOf(10, start), part = chunk.subarray(start, end < 0 ? chunk.length : end);
        link.buffered.push(part);
        link.length += part.length;
        if (link.length > MAX_LINE) { socket.destroy(); return; }
        if (end < 0) return;
        const line = Buffer.concat(link.buffered, link.length).toString("utf8");
        link.buffered = [];
        link.length = 0;
        start = end + 1;
        try { this.receive(link, JSON.parse(line), remote); }
        catch (error) {
          this.log("peer-message-refused", { player: link.peer?.name, message: error.message });
          if (!link.peer) { socket.end(`${JSON.stringify({ t: "refused", reason: error.message })}\n`); return; }
        }
        if (socket.destroyed) return;
      }
    });
  }

  receive(link, message, remote) {
    if (!link.peer) {
      if (message.t !== "hello") throw Error("Say hello first");
      this.hello(link, message, remote);
      return;
    }
    const { peer } = link;
    if (peer.link !== link.socket) return;
    const now = this.clock();
    peer.heardAt = now;
    switch (message.t) {
      case "ping": peer.send({ t: "pong", at: message.at }); if (Number.isFinite(message.rtt)) peer.latency = message.rtt; return;
      case "ask": this.answer(peer, message); return;
      case "watch": this.watch(peer, message); return;
      case "unwatch": peer.watches.get(message.id)?.(); peer.watches.delete(message.id); return;
      case "path": this.paths.report(peer, { path: message.path, state: message.state, rtt: message.rtt }); return;
      case "net": peer.connectivity(message); this.log("peer-connectivity", { player: peer.name, nat: peer.nat }); return;
      case "maps": peer.hasMaps(message.maps); return;
      case "progress": this.hosts.reportProgress(peer, message); return;
      case "quit": this.remove(peer, "the game closed"); link.socket.end(); return;
      default: throw Error(`Unknown message ${message.t}`);
    }
  }

  hello(link, hello, remote) {
    if (hello.protocol !== PROTOCOL) throw Error(hello.protocol < PROTOCOL
      ? "Update your BattleCat client to play on this server" : "This server needs an update before you can play on it");
    const account = this.authority.verifyAccess(hello.token);
    if (!account) throw Error("Your session has ended. Sign in again in the launcher");
    if (!this.authority.allowsBuild(hello.build)) throw Error("This server does not allow your game version");
    if (!port(hello.gamePort) || !port(hello.tunnelPort)) throw Error("Invalid local ports");
    let peer = this.peers.get(account.profile);
    const token = Buffer.from(String(hello.resume ?? "")), resumed = peer && Buffer.from(peer.resume);
    if (peer && token.length === resumed.length && timingSafeEqual(token, resumed) && peer.build === hello.build) {
      const previous = peer.link;
      peer.link = link.socket;
      previous?.destroy();
      for (const end of peer.watches.values()) end();
      peer.watches.clear();
      Object.assign(peer, { heardAt: this.clock(), lostAt: null, gamePort: hello.gamePort, tunnelPort: hello.tunnelPort });
      peer.connectivity(hello.net);
      peer.hasMaps(hello.maps);
    } else {
      if (peer) this.remove(peer, "the player started the game again");
      peer = new Peer(account, hello, this.clock);
      peer.link = link.socket;
      this.peers.set(peer.profile, peer);
    }
    link.peer = peer;
    peer.send({ t: "welcome", protocol: PROTOCOL, resume: peer.resume, resumed: Boolean(hello.resume && peer.resume === hello.resume),
      rules: this.settings.p2p.rules, stunServers: this.settings.p2p.stunServers, paths: [...peer.paths].map(path => path.name) });
    this.log("peer-connected", { player: peer.name, profile: peer.profile, build: peer.build, remote, nat: peer.nat, addresses: peer.addresses.length,
      maps: peer.maps.size, allowHosting: peer.allowHosting });
  }

  unlinked(peer) {
    peer.link = null;
    peer.lostAt = this.clock();
    for (const end of peer.watches.values()) end();
    peer.watches.clear();
    this.log("peer-link-lost", { player: peer.name, hosting: peer.hosting.size });
  }

  /// The game is gone: ends its matches and paths.
  remove(peer, reason) {
    if (this.peers.get(peer.profile) !== peer) return;
    this.peers.delete(peer.profile);
    this.hosts.hostLost(peer, reason);
    for (const end of peer.watches.values()) end();
    peer.watches.clear();
    // A host's program serves the world a little longer, so those paths close with the match.
    for (const path of [...peer.paths]) if (!path.used || path.member === peer) this.paths.close(path);
    const { link } = peer;
    peer.link = null;
    link?.end();
    this.log("peer-removed", { player: peer.name, reason });
  }

  answer(peer, { id, to, line }) {
    this.gateway.ask(peer, to, line).then(ok => peer.send({ t: "answer", id, ok }), error => {
      this.log("peer-request-refused", { player: peer.name, verb: String(line).split(" ", 1)[0].slice(0, 32), message: error.message });
      peer.send({ t: "answer", id, error: error.message });
    });
  }

  watch(peer, { id, handle }) {
    if (peer.watches.has(id) || peer.watches.size >= 4) throw Error("Too many lobby watchers");
    try { peer.watches.set(id, this.gateway.watch(peer, handle, value => peer.send({ t: "event", id, value }))); }
    catch (error) { peer.send({ t: "event", id, error: error.message }); }
  }

  prune() {
    const now = this.clock();
    for (const peer of [...this.peers.values()]) {
      if (peer.link && now - peer.heardAt > SILENT_MS) peer.link.destroy();
      else if (!peer.link && peer.lostAt !== null && now - peer.lostAt > RESUME_MS) this.remove(peer, "the link did not come back");
    }
  }

  /// Whether this player has a connected peer host for their current build (used in hybrid mode).
  hasMenuPeer(session) {
    const peer = this.peers.get(session.claims.profileId);
    return Boolean(peer?.connected && peer.build === session.claims.appBuildId);
  }

  /// The player's own game server, which runs their menu and Practice.
  menuServer(session) {
    const peer = this.peers.get(session.claims.profileId);
    if (!peer?.connected || peer.build !== session.claims.appBuildId) throw Error("The player's game is not connected to the match service");
    return { address: "127.0.0.1", port: peer.gamePort, connectionType: 1 };
  }

  snapshot() {
    return { players: [...this.peers.values()].map(peer => ({ name: peer.name, profile: peer.profile, connected: peer.connected, nat: peer.nat,
      allowHosting: peer.allowHosting, maps: peer.maps.size, hosting: peer.hosting.size })),
      matches: this.hosts.snapshot(), paths: this.paths.snapshot(), relay: this.datagrams.snapshot() };
  }

  async close() {
    clearInterval(this.timer);
    for (const socket of this.links) socket.destroy();
    await Promise.all([new Promise(resolve => this.server.close(resolve)), this.datagrams.close()]);
  }
}

module.exports = { Hub, Peer, PROTOCOL, RULES };
