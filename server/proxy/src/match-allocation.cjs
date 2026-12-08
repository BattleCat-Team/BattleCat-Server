"use strict";
// Frozen rosters and private handoffs outlive their matchmaking channels.
const { randomUUID } = require("node:crypto");
const { nativeUuid } = require("./wire.cjs");
const { objectivesReady } = require("./match-catalog.cjs");
const { issueTicket, ticketPlayer } = require("./tickets.cjs");
const { placeTeams } = require("./team-placement.cjs");
const { matchAssignment, localGameInfo, resolveGameServer, prepareMenuReturn, pushMenuReturn, loadedMatchResponse } = require("./services/group.cjs");

const LOAD_TIMEOUT = 120000;
const LEASE_TIMEOUT = 60000;

class MatchAllocations {
  constructor({ matchmaking, matches, issuedTokens, key, gameServer, groupChannels, clock = Date.now }) {
    this.matchmaking = matchmaking;
    this.matches = matches;
    this.issuedTokens = issuedTokens;
    this.key = key;
    this.gameServer = gameServer;
    this.groupChannels = groupChannels;
    this.clock = clock;
    this.running = new Map();
  }

  reason(lobby, force = false) {
    if (lobby.playlist?.screen === 6) return "Versus-bots matches are not implemented";
    if (lobby.ballot.state !== "ready") return "Finish map voting first";
    if (lobby.members.size < (force ? 1 : this.matchmaking.minimumPlayers(lobby))) return "Not enough players";
    if (!force && !this.matchmaking.fillsWithBots(lobby)) {
      const party = lobby.members.values().next().value.partyId;
      if (party && [...lobby.members.values()].every(member => member.partyId === party)) return "Waiting for an opposing player";
    }
    const catalog = this.matchmaking.catalog(lobby.build);
    const map = catalog.maps.find(m => m.key === lobby.map);
    if (!map.loading?.spawns[lobby.mode]) return "Loading data for this map and mode has not been reconstructed";
    const rules = catalog.modes.find(m => m.key === lobby.mode).rules;
    if (!rules) return "Match rules for this mode have not been reconstructed";
    if (!objectivesReady(rules, map.loading)) {
      return "Objectives for this map have not been reconstructed";
    }
    return null;
  }

  start(id, force = false) {
    this.prune();
    const maker = this.matchmaking;
    maker.prune();
    const lobby = maker.lobbies.get(id);
    if (!lobby) throw Error("Unknown waiting lobby");
    const reason = this.reason(lobby, force);
    if (reason) throw Error(reason);
    if (this.running.size >= maker.limit) throw Error("Match limit reached");
    const now = this.clock(), matchId = randomUUID(), instance = `match_${matchId}`;
    const members = [...lobby.members.values()];
    const placements = placeTeams(members, lobby.capacity);
    if (!placements) throw Error("The roster cannot fit without splitting a party");
    const rosterTeamSizes = [0, 0];
    for (const { team } of placements) rosterTeamSizes[team]++;
    // Complete every credential and placement before publishing any assignment.
    const pending = members.map((member, index) => {
      const session = this.issuedTokens.get(member.authentication);
      if (!session || session.expires <= now || session.claims.gameSessionId !== member.gameSession ||
          session.claims.profileId !== member.profile || session.claims.appBuildId !== lobby.build)
        throw Error("A queued player's login expired");
      if (this.matches.has(member.gameSession)) throw Error("A player already has a gameplay assignment");
      const endpoint = resolveGameServer(this.gameServer, session);
      const ticket = issueTicket(this.key, `match-${matchId}`, lobby.build, member.authentication, ticketPlayer(session.claims), Math.floor(now / 1000));
      const gameInfo = localGameInfo(nativeUuid(matchId), endpoint, instance);
      const placement = { id: matchId, map: lobby.map, mode: lobby.mode, capacity: lobby.capacity,
        rosterSize: members.length, rosterTeamSizes, ...placements[index] };
      const partyGuid = member.partyId && nativeUuid(member.partyId);
      return { member, value: { ticket, gameInfo, endpoint, instance, profile: member.profile,
        partyGuid, expires: now + LOAD_TIMEOUT, loaded: false, sessionRestored: false, match: placement } };
    });
    const partyFollowers = new Map();
    for (const item of pending) {
      const { member, value } = item;
      if (!member.follower) continue;
      const send = member.follower.prepare(value, member.partyId);
      if (!member.partyId) {
        item.send = send;
        continue;
      }
      if (!partyFollowers.has(member.partyId)) partyFollowers.set(member.partyId, []);
      partyFollowers.get(member.partyId).push(send);
    }
    for (const item of pending) {
      const { member, value } = item;
      if (member.follower) continue;
      const grant = member.partyId && randomUUID();
      if (grant) value.partyHandoff = {
        party: value.partyGuid, grant, login: member.authentication, expires: now + LOAD_TIMEOUT,
        followers: partyFollowers.get(member.partyId),
      };
      const response = matchAssignment(value.ticket, value.gameInfo, grant);
      item.send = () => member.channel.push(response);
    }
    for (const member of members) if (member.partyId &&
      !maker.partyIsCurrent(member.partyId, member.partyGroup, member.partyRevision, lobby.build))
      throw Error("Party roster changed before allocation");
    const record = { id: matchId, lobby: lobby.id, build: lobby.build, map: lobby.map, mode: lobby.mode,
      capacity: lobby.capacity, playlist: lobby.playlist.name, players: pending.map(({ member, value }) => ({
        gameSession: member.gameSession, profile: member.profile, name: member.name,
        partyId: member.partyId,
        partyGroup: member.partyGroup,
        team: value.match.team, slot: value.match.slot, state: "loading", expires: now + LOAD_TIMEOUT, deadline: now + LOAD_TIMEOUT,
      })) };
    this.running.set(matchId, record);
    maker.lobbies.delete(lobby.id);
    for (const { member, value } of pending) {
      this.matches.set(member.gameSession, value);
      maker.members.delete(member.gameSession);
      delete member.channel.queueMember;
    }
    for (const { send } of pending) send?.();
    return this.view(record);
  }

  report(gameSession, id, phase) {
    const phases = ["loading", "ready", "playing", "left"];
    if (!phases.includes(phase)) throw Error("Invalid match phase");
    const record = this.running.get(id);
    const player = record?.players.find(p => p.gameSession === gameSession);
    if (!player || player.state === "left" || player.state === "failed") throw Error("Unknown active match member");
    const current = this.matches.get(gameSession);
    // A leaving player's group assignment may already be cleared by return-to-menu; that absence is
    // itself the exit, so still record "left". Any other phase (or a different match) stays an error.
    if (current ? current.match?.id !== id : phase !== "left")
      throw Error("The match assignment is no longer current");
    if (phases.indexOf(phase) < phases.indexOf(player.state)) throw Error("A match member cannot return to an earlier phase");
    if (player.state === "loading" && player.deadline <= this.clock()) throw Error("The match load timed out");
    player.state = phase;
    player.expires = phase === "loading" ? Math.min(player.deadline, this.clock() + LEASE_TIMEOUT) : this.clock() + LEASE_TIMEOUT;
    if (current) current.expires = player.expires;
    if (phase === "ready" || phase === "playing") {
      current.loaded = true;
      const channel = [...this.groupChannels].findLast(c => c.pendingMatch === current && c.groupSession.expires > this.clock());
      if (channel) {
        const response = loadedMatchResponse(channel, current);
        if (response) channel.push(response);
      }
    }
    if (phase === "left") this.matches.delete(gameSession);
    return { accepted: true };
  }

  stop(id) {
    this.prune();
    const record = this.running.get(id);
    if (!record) throw Error("Unknown active match");
    const returned = this.returnPlayers(record, record.players);
    this.running.delete(id);
    return { id, returned };
  }

  returnParty(gameSession) {
    this.prune();
    const id = this.matches.get(gameSession)?.match?.id;
    const record = this.running.get(id);
    const player = record?.players.find(p => p.gameSession === gameSession);
    if (!player) return null;
    const party = player.partyId && this.matchmaking.readParty(player.partyId, record.build);
    if (party?.groupId !== player.partyGroup || !party?.members.includes(player.profile) || party.members.length === 1)
      return { id, returned: this.returnPlayers(record, [player]) };
    if (party.leader !== player.profile) throw Error("Only the party leader can return with the party");
    const selected = record.players.filter(p => p.partyId === player.partyId && party.members.includes(p.profile));
    return { id, returned: this.returnPlayers(record, selected) };
  }

  returnPlayers(record, players) {
    const handoffs = players.filter(p => this.matches.get(p.gameSession)?.match?.id === record.id)
      .map(p => prepareMenuReturn(p.profile, { matchKey: this.key,
        matches: new Map([[p.gameSession, this.matches.get(p.gameSession)]]),
        groupChannels: this.groupChannels, gameServer: this.gameServer, playerParty: this.matchmaking.playerParty }));
    for (const { games, channel, response } of handoffs) {
      for (const game of games) this.matches.delete(game);
      pushMenuReturn(channel, response);
    }
    return handoffs.length;
  }

  prune() {
    const now = this.clock();
    for (const [id, record] of this.running) {
      for (const player of record.players) if (!["left", "failed"].includes(player.state) &&
          (player.expires <= now || this.matches.get(player.gameSession)?.match?.id !== id)) {
        player.state = player.expires <= now ? "failed" : "left";
        if (this.matches.get(player.gameSession)?.match?.id === id) this.matches.delete(player.gameSession);
      }
      if (record.players.every(p => p.state === "left" || p.state === "failed")) {
        if (!record.players.some(p => p.state === "failed")) this.running.delete(id);
        else if (record.endedAt === undefined) record.endedAt = now;
        else if (now - record.endedAt >= LEASE_TIMEOUT) this.running.delete(id);
      }
    }
  }

  tick() {
    this.prune();
    for (const lobby of this.matchmaking.lobbies.values()) {
      if (lobby.ballot.state !== "ready" || lobby.startError || this.reason(lobby)) continue;
      // Publish the winner before the assignment causes clients to leave the frontend.
      if (lobby.selectedAt === undefined) { lobby.selectedAt = this.clock(); continue; }
      if (this.clock() - lobby.selectedAt < 2000) continue;
      try { this.start(lobby.id); }
      catch (error) { lobby.startError = error.message; }
    }
  }

  view(record) {
    return { id: record.id, lobby: record.lobby, build: record.build, map: record.map, mode: record.mode,
      capacity: record.capacity, playlist: record.playlist,
      state: record.players.some(p => p.state === "loading") ? "loading" :
        record.players.some(p => p.state === "playing") ? "playing" : record.players.some(p => p.state === "ready") ? "ready" : "failed",
      players: record.players.map(({ profile, name, team, slot, state }) => ({ profile, name, team, slot, state })) };
  }

  snapshot() { this.prune(); return [...this.running.values()].map(record => this.view(record)); }
}

module.exports = { MatchAllocations };
