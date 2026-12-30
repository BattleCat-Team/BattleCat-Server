"use strict";
// Frozen rosters and private handoffs outlive their matchmaking channels.
const { randomUUID } = require("node:crypto");
const { nativeUuid, packet, varint } = require("./wire.cjs");
const { objectivesReady, modeSpawns } = require("./match-catalog.cjs");
const { issueTicket, ticketPlayer } = require("./tickets.cjs");
const { placeTeams } = require("./team-placement.cjs");
const { inputsAgree } = require("./input-matching.cjs");
const { matchAssignment, localGameInfo, resolveGameServer, prepareMenuReturn, pushMenuReturn, loadedMatchResponse } = require("./services/group.cjs");

const LOAD_TIMEOUT = 120000;
const LEASE_TIMEOUT = 60000;
/// How long the vote's winner shows before the match starts; the lobby gathered its players before the vote.
const WINNER_SHOWN_MS = 3000;
const playerCount = count => packet(2, varint(count));
/// Whether a player queued with someone else of `members`, for the Party Match Complete medal.
const inParty = (member, members) => Boolean(member.partyId) && members.some(other => other !== member && other.partyId === member.partyId);

class MatchAllocations {
  /// `hosts` chooses the player whose PC runs each match (p2p/hosts.cjs); without it every match runs on `gameServer`.
  /// `matchServer` is this machine's own; `gameServer` is where the menu runs, which may be an extension VPS.
  /// `hosting` lets hybrid servers toggle dedicated/p2p routing live without restarting.
  constructor({ matchmaking, matches, issuedTokens, key, gameServer, matchServer = gameServer, groupChannels, hosts = null, extensions = null,
    hosting = { dedicated: !hosts, p2p: Boolean(hosts) }, winnerShownMs = WINNER_SHOWN_MS, clock = Date.now }) {
    this.matchmaking = matchmaking;
    this.matches = matches;
    this.issuedTokens = issuedTokens;
    this.key = key;
    this.gameServer = gameServer;
    this.matchServer = matchServer;
    this.groupChannels = groupChannels;
    this.winnerShownMs = winnerShownMs;
    this.clock = clock;
    this.running = new Map();
    this.hosts = hosts;
    this.extensions = extensions;
    this.hosting = hosting;
    if (hosts) hosts.allocations = this;
    if (this.matchmaking) {
      this.matchmaking.onLateJoin = (members, selected, party, region) => this.lateJoin(members, selected, party, region);
    }
  }

  useP2p() { return Boolean(this.hosts && this.hosting.p2p); }
  canUseDedicated() { return Boolean(this.hosting.dedicated); }
  lobbyUsesP2p(lobby) {
    if (!this.useP2p()) return false;
    if (!this.canUseDedicated()) return true;
    return Boolean(lobby.p2p);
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
    if (!modeSpawns(catalog, map, lobby.mode)) return "Loading data for this map and mode has not been reconstructed";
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
    const p2p = this.lobbyUsesP2p(lobby);
    const hosting = p2p ? this.hosts.chosen(lobby) : null;
    if (p2p && !hosting) throw Error("No match host is ready");
    if (!p2p && !this.canUseDedicated()) throw Error("No match host is ready");
    const rosterTeamSizes = [0, 0];
    for (const { team } of placements) rosterTeamSizes[team]++;
    const firstSession = members.length ? this.issuedTokens.get(members[0].authentication) : null;
    const chosenExtension = !p2p && this.extensions && firstSession
      ? this.extensions.chooseForLobby(members, lobby.build, resolveGameServer(this.matchServer, firstSession), lobby.anyRegion ? null : lobby.region)
      : null;
    // Complete every credential and placement before publishing any assignment.
    const pending = members.map((member, index) => {
      const session = this.issuedTokens.get(member.authentication);
      if (!session || session.expires <= now || session.claims.gameSessionId !== member.gameSession ||
          session.claims.profileId !== member.profile || session.claims.appBuildId !== lobby.build)
        throw Error("A queued player's login expired");
      if (this.matches.has(member.gameSession)) throw Error("A player already has a gameplay assignment");
      const endpoint = hosting
        ? this.hosts.endpoint(hosting.host, member.profile)
        : chosenExtension ? chosenExtension.endpoint : resolveGameServer(this.matchServer, session);
      const ticket = issueTicket(this.key, `match-${matchId}`, lobby.build, member.authentication, ticketPlayer(session.claims), Math.floor(now / 1000));
      const gameInfo = localGameInfo(nativeUuid(matchId), endpoint, instance);
      const placement = { id: matchId, map: lobby.map, mode: lobby.mode, capacity: lobby.capacity,
        ...(lobby.playlist?.id ? { playlist: lobby.playlist.id } : {}),
        rosterSize: members.length, rosterTeamSizes, ...placements[index], rating: member.rating,
        ...(inParty(member, members) ? { party: true } : {}), ...(member.follower ? { searched: false } : {}) };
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
      item.send = () => this.matchmaking.afterDeparture(member.gameSession, () => member.channel.push(response));
    }
    for (const member of members) if (member.partyId &&
      !maker.partyIsCurrent(member.partyId, member.partyGroup, member.partyRevision, lobby.build))
      throw Error("Party roster changed before allocation");
    const record = { id: matchId, lobby: lobby.id, build: lobby.build, map: lobby.map, mode: lobby.mode,
      capacity: lobby.capacity, playlist: lobby.playlist.name, playlistId: lobby.playlist?.id || null, p2p: Boolean(hosting),
      ...(chosenExtension ? { extensionId: chosenExtension.id, region: chosenExtension.region } : {}),
      startedAt: now, inGameAt: null, joinable: true,
      players: pending.map(({ member, value }) => ({
        gameSession: member.gameSession, profile: member.profile, name: member.name, rating: member.rating,
        partyId: member.partyId,
        partyGroup: member.partyGroup,
        input: member.input,
        team: value.match.team, slot: value.match.slot, state: "loading", expires: now + LOAD_TIMEOUT, deadline: now + LOAD_TIMEOUT,
      })) };
    this.running.set(matchId, record);
    if (hosting) {
      record.host = hosting.host.profile;
      // The players' PCs must know their route to the host before the game uses it.
      this.hosts.begin(record, hosting);
    }
    maker.lobbies.delete(lobby.id);
    for (const { member, value } of pending) {
      this.matches.set(member.gameSession, value);
      maker.members.delete(member.gameSession);
      delete member.channel.queueMember;
    }
    for (const { send } of pending) send?.();
    return this.view(record);
  }

  /// Starts a lobby's match as soon as its host is chosen (the consoles' start commands).
  async startHosted(id, force = false) {
    const lobby = this.matchmaking.lobbies.get(id);
    if (lobby && this.lobbyUsesP2p(lobby) && !this.reason(lobby, force)) {
      const election = await this.hosts.prepare(lobby).done;
      if (election.state === "ready") {
        this.dropUnreachable(lobby, election);
      } else {
        throw Error(election.reason);
      }
    }
    return this.start(id, force);
  }

  /// Players who can reach the host neither directly nor through the relay leave the lobby.
  dropUnreachable(lobby, election) {
    if (!election.unreachable.length) return;
    for (const profile of election.unreachable.splice(0)) {
      const member = [...lobby.members.values()].find(member => member.profile === profile);
      if (member) this.matchmaking.drop(member);
    }
    this.hosts.rosterShrank(lobby, election);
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
    if (phase === "playing" && record.inGameAt === null) record.inGameAt = this.clock();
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

  reportJoinable(id, joinable) {
    const record = this.running.get(id);
    if (!record) return { id, updated: false };
    record.joinable = Boolean(joinable);
    return { id, joinable: record.joinable, updated: true };
  }

  canLateJoin(record, now = this.clock()) {
    if (!record.joinable) return false;
    if (record.extensionId && !this.extensions.accepts(record.extensionId)) return false;
    const active = record.players.filter(p => !["left", "failed"].includes(p.state));
    if (!active.length || active.length >= record.capacity) return false;
    if (record.inGameAt !== null) {
      const catalog = this.matchmaking.catalog(record.build);
      const rules = catalog.modes.find(m => m.key === record.mode)?.rules;
      const durationMs = rules?.stateDurationsMs?.[11];
      if ((rules?.rounds ?? 1) <= 1 && durationMs > 0) {
        const cutoffMs = Math.min(durationMs / 2, Math.max(60000, durationMs / 4));
        if (now - record.inGameAt >= durationMs - cutoffMs) return false;
      }
    }
    return true;
  }

  /// Assigns a solo player or party into an open slot (replacing a bot) of an eligible running match,
  /// in `region` if one is given.
  /// Returns the wire response (playerCount + matchAssignment) on success, or null if none qualifies.
  lateJoin(members, selected, party, region = null) {
    this.prune();
    if (!members.length) return null;
    const build = members[0].build;
    const now = this.clock();
    const profiles = new Set(members.map(m => m.profile));
    const allCanP2p = members.every(m => this.lobbyUsesP2p({ p2p: m.p2p }));
    let chosen = null;
    const preferredRegion = !allCanP2p && this.extensions ? members[0].region : null;
    for (const record of this.running.values()) {
      if (record.build !== build || (record.p2p && !allCanP2p) || !this.canLateJoin(record, now)) continue;
      if (record.extensionId && !this.extensions.canReach(members, record.extensionId)) continue;
      if (region && record.region && record.region.toLowerCase() !== region.toLowerCase()) continue;
      if (record.p2p && this.hosts && !this.hosts.canJoin(record, [...profiles])) continue;
      if (!selected.some(p => p.screen !== 6 && p.modes.includes(record.mode) && p.maps.includes(record.map))) continue;
      const active = record.players.filter(p => !["left", "failed"].includes(p.state));
      if (active.some(p => profiles.has(p.profile)) || !inputsAgree([...active, ...members])) continue;
      const half = record.capacity / 2;
      const teamCounts = [0, 0], teamRatings = [0, 0];
      for (const p of active) {
        teamCounts[p.team]++;
        teamRatings[p.team] += p.rating ?? 0;
      }
      const candidates = [0, 1].filter(t => teamCounts[t] + members.length <= half);
      if (!candidates.length) continue;
      // The smaller team, or the weaker of two equal ones.
      const team = candidates.sort((a, b) => teamCounts[a] - teamCounts[b] || teamRatings[a] - teamRatings[b])[0];
      const sameRegion = !preferredRegion || !record.region || record.region.toLowerCase() === preferredRegion.toLowerCase();
      const ping = preferredRegion ? this.extensions.pingForRegion(members[0].pings, record.region) : 0;
      const better = !chosen
        || (sameRegion && !chosen.sameRegion)
        || (sameRegion === chosen.sameRegion && (ping < chosen.ping || (ping === chosen.ping && active.length > chosen.active.length)));
      if (better) {
        chosen = { record, active, team, half, sameRegion, ping };
      }
    }
    if (!chosen) return null;
    const { record, active, team, half } = chosen;
    const usedSlots = new Set(active.filter(p => p.team === team).map(p => p.slot));
    const freeSlots = [];
    for (let slot = 0; slot < half && freeSlots.length < members.length; slot++) {
      if (!usedSlots.has(slot)) freeSlots.push(slot);
    }
    if (freeSlots.length < members.length) return null;
    const instance = `match_${record.id}`;
    const rosterSize = active.length + members.length;
    const pending = members.map((member, index) => {
      const session = this.issuedTokens.get(member.authentication);
      if (!session || session.expires <= now || session.claims.gameSessionId !== member.gameSession ||
          session.claims.profileId !== member.profile || session.claims.appBuildId !== record.build)
        return null;
      if (this.matches.has(member.gameSession)) return null;
      const endpoint = record.p2p
        ? this.hosts.endpointIn(record, member.profile)
        : record.extensionId && this.extensions
          ? this.extensions.endpointById(record.extensionId, record.build, resolveGameServer(this.matchServer, session))
          : resolveGameServer(this.matchServer, session);
      const ticket = issueTicket(this.key, `match-${record.id}`, record.build, member.authentication, ticketPlayer(session.claims), Math.floor(now / 1000));
      const gameInfo = localGameInfo(nativeUuid(record.id), endpoint, instance);
      const placement = { id: record.id, map: record.map, mode: record.mode, capacity: record.capacity,
        ...(record.playlistId ? { playlist: record.playlistId } : {}),
        rosterSize, team, slot: freeSlots[index], rating: member.rating, ...(inParty(member, members) ? { party: true } : {}),
        ...(member.follower ? { searched: false } : {}) };
      const partyGuid = member.partyId && nativeUuid(member.partyId);
      return { member, value: { ticket, gameInfo, endpoint, instance, profile: member.profile,
        partyGuid, expires: now + LOAD_TIMEOUT, loaded: false, sessionRestored: false, match: placement } };
    });
    if (pending.some(item => !item)) return null;
    const partyFollowers = new Map();
    for (const item of pending) {
      const { member, value } = item;
      if (!member.follower) continue;
      const send = member.follower.prepare(value, member.partyId);
      if (member.partyId) {
        if (!partyFollowers.has(member.partyId)) partyFollowers.set(member.partyId, []);
        partyFollowers.get(member.partyId).push(send);
      }
    }
    let searcher = null, assignment = null;
    for (const item of pending) {
      const { member, value } = item;
      if (member.follower) continue;
      const grant = member.partyId && randomUUID();
      if (grant) value.partyHandoff = {
        party: value.partyGuid, grant, login: member.authentication, expires: now + LOAD_TIMEOUT,
        followers: partyFollowers.get(member.partyId),
      };
      searcher = member;
      assignment = matchAssignment(value.ticket, value.gameInfo, grant);
    }
    if (party && !this.matchmaking.partyIsCurrent(party.id, party.groupId, party.revision, record.build))
      return null;
    for (const { member, value } of pending) {
      // Remove any prior left/failed record for this player so report() does not match the stale entry.
      record.players = record.players.filter(p => p.gameSession !== member.gameSession && p.profile !== member.profile);
      record.players.push({
        gameSession: member.gameSession, profile: member.profile, name: member.name, rating: member.rating,
        partyId: member.partyId, partyGroup: member.partyGroup, input: member.input,
        team: value.match.team, slot: value.match.slot, state: "loading",
        expires: now + LOAD_TIMEOUT, deadline: now + LOAD_TIMEOUT,
      });
      this.matches.set(member.gameSession, value);
    }
    if (record.p2p) this.hosts?.join(record, [...profiles]);
    // The answer to the search carries the match only when the player has no menu to leave first.
    if (!this.matchmaking.inMenu(searcher.gameSession)) return Buffer.concat([playerCount(rosterSize), assignment]);
    this.matchmaking.afterDeparture(searcher.gameSession, () => searcher.channel.push(assignment));
    return playerCount(rosterSize);
  }

  stop(id) {
    this.prune();
    const record = this.running.get(id);
    if (!record) throw Error("Unknown active match");
    const returned = this.returnPlayers(record, record.players);
    this.running.delete(id);
    return { id, returned };
  }

  /// Ends a match whose host is gone: everyone still in it returns to the menu.
  abandon(id) {
    const record = this.running.get(id);
    if (!record) return 0;
    this.running.delete(id);
    return this.sendToMenu(record, record.players);
  }

  /// Returns each player who can still be told; the others are released so they can queue again.
  sendToMenu(record, players) {
    let returned = 0;
    for (const player of players) {
      try { returned += this.returnPlayers(record, [player]); }
      catch {
        if (this.matches.get(player.gameSession)?.match?.id === record.id) this.matches.delete(player.gameSession);
      }
    }
    return returned;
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
    this.hosts?.tick(this.matchmaking.lobbies);
    for (const lobby of this.matchmaking.lobbies.values()) {
      if (lobby.startError && this.clock() - (lobby.startErrorAt ?? 0) >= 5000) {
        lobby.startError = undefined;
        lobby.startErrorAt = undefined;
      }
      if (lobby.ballot.state !== "ready" || lobby.startError || this.reason(lobby)) continue;
      // Publish the winner before leaving the frontend.
      if (lobby.selectedAt === undefined) { lobby.selectedAt = this.clock(); continue; }
      if (this.clock() - lobby.selectedAt < this.winnerShownMs) continue;
      if (this.lobbyUsesP2p(lobby)) {
        try {
          const election = this.hosts.prepare(lobby);
          if (election.state === "ready") {
            this.dropUnreachable(lobby, election);
            if (!this.matchmaking.lobbies.has(lobby.id) || this.reason(lobby) || this.hosts.prepare(lobby) !== election) continue;
          } else {
            continue;
          }
        } catch (error) {
          lobby.startError = error.message;
          lobby.startErrorAt = this.clock();
          continue;
        }
      }
      try { this.start(lobby.id); }
      catch (error) { lobby.startError = error.message; lobby.startErrorAt = this.clock(); }
    }
  }

  view(record) {
    return { id: record.id, lobby: record.lobby, build: record.build, map: record.map, mode: record.mode,
      ...(record.host ? { host: record.host } : {}),
      ...(record.extensionId ? { extensionId: record.extensionId } : {}),
      ...(record.region ? { region: record.region } : {}),
      capacity: record.capacity, playlist: record.playlist, joinable: this.canLateJoin(record, this.clock()),
      state: record.players.some(p => p.state === "loading") ? "loading" :
        record.players.some(p => p.state === "playing") ? "playing" : record.players.some(p => p.state === "ready") ? "ready" : "failed",
      players: record.players.map(({ profile, name, team, slot, state }) => ({ profile, name, team, slot, state })) };
  }

  snapshot() { this.prune(); return [...this.running.values()].map(record => this.view(record)); }
}

module.exports = { MatchAllocations };
