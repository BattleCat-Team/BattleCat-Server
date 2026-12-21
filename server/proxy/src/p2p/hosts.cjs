"use strict";
// Chooses the player whose PC runs a match, connects the others to it and ends the match when it goes away.
const { XpGuard } = require("./xp-guard.cjs");

const CANDIDATES = 3;
/// Direct connections normally come up within a few round trips; slower ones count as failed.
const PROBE_MS = 3000;
/// Enough round trips to compare hosts once every path is up.
const SETTLE_MS = 400;
const RETRY_MS = 5000;
/// A late joiner's path has this long to come up, the relay included.
const JOIN_MS = 6000;
/// Players move to their next world while the old one is still reachable.
const LINGER_MS = 10_000;
/// A host that stops talking to this server for this long is gone if its players lost it too.
const SILENCE_MS = 2500;
/// Without any word from the players either, a host may take this long to reconnect.
const HOST_GRACE_MS = 60_000;
const RELAY_PENALTY = 1000, DROPPED_PENALTY = 200, BUSY_PENALTY = 60;
const DROPPED_MEMORY_MS = 600_000;
/// Reach is better through routers that use one public port for every destination.
const NAT_ORDER = ["open", "cone", "unknown", "symmetric", "blocked"];

const gone = state => state === "left" || state === "failed";

class Hosts {
  constructor({ peers, paths, guard = new XpGuard(), grant = async () => {}, log = () => {}, clock = Date.now,
    schedule = (action, ms) => setTimeout(action, ms).unref(), probeMs = PROBE_MS, settleMs = SETTLE_MS }) {
    Object.assign(this, { peers, paths, guard, grant, log, clock, schedule, probeMs, settleMs });
    this.elections = new Map();
    this.hosted = new Map();
    this.dropped = new Map();
    this.allocations = null;
  }

  peer(profile, build) {
    const peer = this.peers.get(profile);
    return peer?.connected && peer.build === build ? peer : null;
  }

  // ---- election -----------------------------------------------------------------------------------------

  signature(lobby) { return [lobby.map, lobby.mode, ...[...lobby.members.keys()].sort()].join("|"); }

  eligible(lobby, members) {
    const alone = members.length === 1;
    return members.filter(peer => peer.maps.has(lobby.map) && (alone || (peer.allowHosting && peer.nat !== "blocked")));
  }

  /// Why the lobby cannot get a host now, or null.
  reason(lobby) {
    const roster = [...lobby.members.values()];
    const members = roster.map(member => this.peer(member.profile, lobby.build));
    const absent = roster.find((_, index) => !members[index]);
    if (absent) return `${absent.name} is not connected to the match service`;
    if (!this.eligible(lobby, members).length) {
      return members.some(peer => peer.maps.has(lobby.map)) ? "Waiting for a player who can host" : "No player has this map's data yet";
    }
    const election = this.elections.get(lobby.id);
    return election?.state === "failed" && election.signature === this.signature(lobby) ? election.reason : null;
  }

  /// The lobby's election, started when there is none for its current players and map.
  prepare(lobby) {
    const signature = this.signature(lobby);
    const current = this.elections.get(lobby.id);
    if (current?.signature === signature && (current.state !== "failed" || this.clock() < current.retryAt)) {
      const host = current.state === "ready" && current.host;
      if (!host || (host.connected && this.peers.get(host.profile) === host)) return current;
    }
    if (current) this.discard(lobby.id);
    const election = { lobby: lobby.id, signature, state: "pending", host: null, members: [], candidates: [], paths: new Map(), unreachable: [] };
    election.done = new Promise(resolve => { election.finish = resolve; });
    this.elections.set(lobby.id, election);
    const reason = this.reason(lobby);
    if (reason) return this.fail(election, reason);
    election.members = [...lobby.members.values()].map(member => this.peer(member.profile, lobby.build));
    election.candidates = this.eligible(lobby, election.members)
      .sort((a, b) => NAT_ORDER.indexOf(a.nat) - NAT_ORDER.indexOf(b.nat) || this.penalty(a) - this.penalty(b) || a.latency - b.latency)
      .slice(0, CANDIDATES);
    for (const host of election.candidates) {
      const paths = election.members.filter(peer => peer !== host).map(member => this.paths.create(host, member));
      election.paths.set(host, paths);
      for (const path of paths) path.listeners.add(() => this.consider(election));
    }
    if (election.members.length === 1) { this.settle(election); return election; }
    this.schedule(() => { election.settled = true; this.consider(election); }, this.settleMs);
    this.schedule(() => this.settle(election), this.probeMs);
    return election;
  }

  fail(election, reason) {
    Object.assign(election, { state: "failed", reason, retryAt: this.clock() + RETRY_MS });
    for (const paths of election.paths.values()) for (const path of paths) this.paths.close(path);
    election.paths.clear();
    election.finish(election);
    return election;
  }

  consider(election) {
    if (election.state === "pending" && election.settled &&
        [...election.paths.values()].flat().every(path => path.state === "direct")) this.settle(election);
  }

  penalty(peer) {
    if (this.clock() - (this.dropped.get(peer.profile) ?? -Infinity) < DROPPED_MEMORY_MS) return DROPPED_PENALTY;
    return peer.hosting.size * BUSY_PENALTY;
  }

  settle(election) {
    if (election.state !== "pending" || this.elections.get(election.lobby) !== election) return;
    let best = null;
    for (const host of election.candidates) {
      if (!host.connected) continue;
      const paths = election.paths.get(host);
      const indirect = paths.filter(path => path.state !== "direct").length;
      const trips = paths.filter(path => path.state === "direct").map(path => path.rtt ?? 0);
      const mean = trips.length ? trips.reduce((sum, rtt) => sum + rtt, 0) / trips.length : 0;
      const score = indirect * RELAY_PENALTY + mean + Math.max(0, ...trips) / 2 + this.penalty(host);
      if (!best || score < best.score) best = { host, paths, score };
    }
    if (!best) { this.fail(election, "The hosting player disconnected"); this.changed(); return; }
    for (const [host, paths] of election.paths) if (host !== best.host) for (const path of paths) this.paths.close(path);
    const reached = new Map();
    for (const path of best.paths) {
      if (path.state === "direct" || this.paths.relayThrough(path)) reached.set(path.member.profile, path);
      else { election.unreachable.push(path.member.profile); this.paths.close(path); }
    }
    Object.assign(election, { state: "ready", host: best.host, route: reached, paths: new Map([[best.host, [...reached.values()]]]) });
    this.log("peer-host-chosen", { lobby: election.lobby, host: best.host.name, score: Math.round(best.score), unreachable: election.unreachable,
      players: [...reached.values()].map(path => ({ name: path.member.name, state: path.state, rtt: path.rtt })) });
    election.finish(election);
    this.changed();
  }

  /// Lets the lobby go on at once instead of at its next check.
  changed() { this.schedule(() => this.allocations?.tick(), 0); }

  discard(lobby) {
    const election = this.elections.get(lobby);
    if (!election) return;
    this.elections.delete(lobby);
    for (const paths of election.paths.values()) for (const path of paths) this.paths.close(path);
    if (election.state === "pending") { Object.assign(election, { state: "failed", reason: "The lobby changed", retryAt: 0 }); election.finish(election); }
  }

  /// Keeps the chosen host after unreachable players left the lobby, unless it left with them.
  rosterShrank(lobby, election) {
    const profiles = new Set([...lobby.members.values()].map(member => member.profile));
    if (!profiles.has(election.host.profile)) return this.discard(lobby.id);
    for (const [profile, path] of election.route) if (!profiles.has(profile)) { election.route.delete(profile); this.paths.close(path); }
    election.signature = this.signature(lobby);
  }

  // ---- running matches ------------------------------------------------------------------------------------

  /// The host of a lobby whose election is over; throws otherwise.
  chosen(lobby) {
    const election = this.elections.get(lobby.id);
    if (election?.state !== "ready" || election.signature !== this.signature(lobby)) throw Error(election?.reason ?? "No host has been chosen yet");
    if (!election.host.connected || this.peers.get(election.host.profile) !== election.host) throw Error("The hosting player disconnected");
    return election;
  }

  /// Takes over a lobby's election for the match it became.
  begin(record, election) {
    this.elections.delete(election.lobby);
    const hosted = { id: record.id, record, host: election.host, startedAt: this.clock(), paths: new Map(election.route),
      accounts: new Map(), progress: new Map(), finished: new Set(), lost: new Set() };
    this.hosted.set(record.id, hosted);
    hosted.host.hosting.add(record.id);
    for (const path of hosted.paths.values()) this.carry(hosted, path);
    return hosted;
  }

  carry(hosted, path) {
    this.paths.use(path, hosted.id);
    path.listeners.add(changed => this.pathChanged(hosted, changed));
  }

  /// Where the player's game finds the match: its own game server, or the tunnel its PC runs to the host.
  endpoint(host, profile) {
    const peer = this.peers.get(profile);
    if (!peer?.connected) throw Error("A player is not connected to the match service");
    return { address: "127.0.0.1", port: peer === host ? peer.gamePort : peer.tunnelPort, connectionType: 1 };
  }

  endpointIn(record, profile) { return this.endpoint(this.hosted.get(record.id).host, profile); }

  canJoin(record, profiles) {
    const hosted = this.hosted.get(record.id);
    return Boolean(hosted?.host.connected && (hosted.host.allowHosting || profiles.every(profile => profile === hosted.host.profile)) &&
      profiles.every(profile => this.peer(profile, record.build)));
  }

  /// Connects players who join a running match; one who cannot reach the host returns to the menu.
  join(record, profiles) {
    const hosted = this.hosted.get(record.id);
    for (const profile of profiles) {
      const member = this.peers.get(profile);
      if (member === hosted.host) continue;
      const previous = hosted.paths.get(profile);
      if (previous) this.schedule(() => this.paths.close(previous), LINGER_MS);
      const path = this.paths.create(hosted.host, member);
      hosted.paths.set(profile, path);
      hosted.lost.delete(profile);
      this.carry(hosted, path);
      const unreached = () => path.state === "probing" || path.state === "lost";
      this.schedule(() => { if (unreached() && this.paths.open.has(path.name)) this.paths.relayThrough(path); }, this.probeMs / 2);
      this.schedule(() => {
        if (!unreached() || hosted.paths.get(profile) !== path || !this.hosted.has(record.id)) return;
        this.log("peer-join-unreachable", { match: record.id, player: member.name, host: hosted.host.name });
        this.allocations?.sendToMenu(record, record.players.filter(player => player.profile === profile && !gone(player.state)));
      }, JOIN_MS);
    }
  }

  pathChanged(hosted, path) {
    const { profile } = path.member;
    if (path.state !== "lost") { hosted.lost.delete(profile); return; }
    this.paths.relayThrough(path);
    hosted.lost.add(profile);
    this.checkHost(hosted);
  }

  /// Ends the match once both this server and the players have lost the host.
  checkHost(hosted) {
    if (this.hosted.get(hosted.id) !== hosted) return;
    const { host } = hosted;
    const silent = this.clock() - host.heardAt;
    const playing = hosted.record.players.filter(player => !gone(player.state) && player.profile !== host.profile);
    const lost = playing.filter(player => hosted.lost.has(player.profile)).length;
    if (!host.connected && silent >= HOST_GRACE_MS) return this.hostLost(host, "no contact");
    if (!lost) return;
    if (lost * 2 >= playing.length && (!host.connected || silent >= SILENCE_MS)) return this.hostLost(host, "players lost the host");
    if (silent < SILENCE_MS + 1000) this.schedule(() => this.checkHost(hosted), 500);
  }

  /// Ends every match the player hosted: the others return to the menu with the experience last reported.
  hostLost(host, reason) {
    if (host.hosting.size) this.dropped.set(host.profile, this.clock());
    for (const id of [...host.hosting]) {
      const hosted = this.hosted.get(id);
      if (!hosted) continue;
      this.log("peer-host-lost", { match: id, host: host.name, reason });
      this.saveProgress(hosted);
      this.allocations?.abandon(id);
      this.end(id);
    }
  }

  /// The match is over for this server. Its paths stay up while the players move on.
  end(id) {
    const hosted = this.hosted.get(id);
    if (!hosted) return;
    this.hosted.delete(id);
    hosted.host.hosting.delete(id);
    hosted.endedAt = this.clock();
    hosted.host.ended.set(id, hosted);
    this.schedule(() => {
      hosted.host.ended.delete(id);
      for (const path of hosted.paths.values()) this.paths.close(path);
    }, LINGER_MS);
  }

  /// A match `host` runs, or ran until a moment ago (its last results are still on their way).
  hostedBy(host, id) {
    const hosted = this.hosted.get(id);
    return hosted?.host === host ? hosted : host.ended.get(id) ?? null;
  }

  /// The match `profile` last joined on this peer.
  hostedFor(host, profile) {
    return [...[...host.hosting].map(id => this.hosted.get(id)), ...host.ended.values()]
      .filter(hosted => hosted?.accounts.has(profile))
      .sort((a, b) => b.accounts.get(profile).joinedAt - a.accounts.get(profile).joinedAt)[0] ?? null;
  }

  // ---- experience -------------------------------------------------------------------------------------------

  account(hosted, profile) {
    if (!hosted.accounts.has(profile)) hosted.accounts.set(profile, this.guard.account());
    return hosted.accounts.get(profile);
  }

  /// The experience earned so far, per player, replacing the host's last report.
  reportProgress(host, { match, players }) {
    const hosted = this.hosted.get(match);
    if (hosted?.host !== host || !players || typeof players !== "object") return;
    for (const [profile, earned] of Object.entries(players).slice(0, 12))
      if (hosted.accounts.has(profile) && !hosted.finished.has(profile)) hosted.progress.set(profile, earned);
  }

  saveProgress(hosted) {
    for (const [profile, earned] of hosted.progress) {
      if (hosted.finished.has(profile)) continue;
      hosted.finished.add(profile);
      const account = this.account(hosted, profile);
      const grants = [];
      const xp = this.guard.player(account, profile, earned.xp);
      if (xp) grants.push(`grant-xp ${profile} ${xp}`);
      for (const [kind, verb] of [["weapons", "grant-weapon-xp"], ["characters", "grant-character-xp"]])
        for (const [id, value] of Object.entries(earned[kind] ?? {}).slice(0, 64)) {
          if (!/^[0-9A-F]{32}$/u.test(id)) continue;
          const allowed = this.guard.item(account, kind, id, value);
          if (allowed) grants.push(`${verb} ${profile} ${id} ${allowed}`);
        }
      this.log("peer-progress-saved", { match: hosted.id, profile, xp, grants: grants.length });
      (async () => { for (const line of grants) await this.grant(line); })()
        .catch(error => this.log("peer-progress-failed", { match: hosted.id, profile, message: error.message }));
    }
  }

  // ---- upkeep -------------------------------------------------------------------------------------------------

  tick(lobbies) {
    for (const id of this.elections.keys()) if (!lobbies.has(id)) this.discard(id);
    for (const hosted of [...this.hosted.values()]) {
      if (!this.allocations.running.has(hosted.id)) this.end(hosted.id);
      else if (!hosted.host.connected) this.checkHost(hosted);
    }
  }

  snapshot() {
    return [...this.hosted.values()].map(({ id, host, startedAt, paths }) => ({ match: id, host: host.name, startedAt,
      paths: [...paths.values()].map(path => ({ player: path.member.name, state: path.state, rtt: path.rtt, relay: path.relay })) }));
  }
}

module.exports = { Hosts };
