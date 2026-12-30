"use strict";
// Channel-owned waiting lobbies and server-authoritative map ballots.
const { randomUUID, randomInt } = require("node:crypto");
const { packet, varint } = require("./wire.cjs");
const { CATALOGS, nativeGuid, playableModes, isDisabled } = require("./match-catalog.cjs");

const { Ballot, candidates } = require("./ballot.cjs");
const { placeTeams } = require("./team-placement.cjs");
const { searchInput, inputsAgree } = require("./input-matching.cjs");

/// How long a lobby waits for more players before its vote, and once it is full.
const DEFAULT_PLAYER_WAIT_MS = 30000;
const FULL_LOBBY_WAIT_MS = 2000;
const playerCount = count => packet(2, varint(count));
const unavailable = () => packet(1, varint(11));

class Matchmaking {
  constructor({ limit, lobbyMs, playlists, votingMs = 25000, playerWaitMs = DEFAULT_PLAYER_WAIT_MS, bots = false, inputMatchmaking = false, clock = Date.now, choose = randomInt,
    readParty, playerParty, rating, isP2p = () => false, canQueue = () => true, findFollower, extensions = null, departure = { settleMs: 0, timeoutMs: 5000 } }) {
    this.limit = limit;
    this.bots = bots;
    this.inputMatchmaking = inputMatchmaking;
    this.lobbyMs = lobbyMs;
    this.clock = clock;
    this.playlists = playlists;
    this.votingMs = votingMs;
    this.playerWaitMs = playerWaitMs;
    this.choose = choose;
    this.watchers = new Map();
    /// How long a game that left the menu needs before it can take its match, and how long it may take to leave.
    this.departure = departure;
    /// What follows once a player's game has left the menu, by game session.
    this.departures = new Map();
    this.lobbies = new Map();
    this.members = new Map();
    this.readParty = readParty;
    this.playerParty = playerParty;
    this.rating = rating;
    this.isP2p = isP2p;
    this.canQueue = canQueue;
    this.findFollower = findFollower;
    this.extensions = extensions;
    this.onLateJoin = null;
    this.locked = false;
  }

  setLocked(locked) {
    this.locked = Boolean(locked);
    let cancelled = 0;
    if (this.locked) {
      for (const id of [...this.lobbies.keys()]) {
        this.cancel(id);
        cancelled++;
      }
    }
    return { locked: this.locked, cancelled };
  }

  /// Players a lobby needs before its match can start; bots fill the rest where the build has them.
  minimumPlayers(lobby) {
    if (this.fillsWithBots(lobby)) return 1;
    return lobby.playlist?.minimumPlayers ?? 2;
  }

  fillsWithBots(lobby) {
    return this.bots && lobby.playlist?.screen !== 6 && this.catalog(lobby.build).playerBots;
  }

  catalog(build) {
    const catalog = CATALOGS.find(item => item.build === build);
    if (!catalog) throw Error("Unsupported matchmaking build");
    return catalog;
  }

  plan(build, modeKey, mapKey, capacity) {
    const catalog = this.catalog(build);
    const mode = catalog.modes.find(mode => mode.key === modeKey);
    const map = catalog.maps.find(map => map.key === mapKey);
    if (!mode || !map || !map.modes.includes(modeKey)) throw Error("Incompatible map and mode");
    if (!Number.isInteger(capacity) || capacity < 2 || capacity > 12 || capacity % 2)
      throw Error("Capacity must be an even number from 2 to 12");
    return { mode: mode.key, map: map.key, capacity };
  }

  create(build, mode, map, capacity, { automatic = false, playlist = null, choices = null, p2p = false, region = null, anyRegion = false } = {}) {
    const plan = this.plan(build, mode, map, capacity);
    this.prune();
    if (this.lobbies.size >= this.limit) throw Error("Lobby limit reached");
    const now = this.clock();
    const lobby = { id: randomUUID(), build, ...plan, automatic, playlist, p2p: Boolean(p2p),
      ...(region ? { region, anyRegion } : {}), createdAt: now, expires: now + this.lobbyMs, members: new Map() };
    lobby.definition = playlist ? this.playlists.definition(build, playlist) : null;
    const own = this.pool(build, [map], [mode], true);
    lobby.ballot = new Ballot(choices ?? own, playlist ? this.pool(build, playlist.maps, playlist.modes) : own, this.choose);
    this.lobbies.set(lobby.id, lobby);
    return lobby;
  }

  join(channel, authentication, playlists, authenticationToken, input) {
    this.prune();
    if (this.locked) return unavailable();
    const claims = authentication.claims;
    const search = playlists.map(p => p.id.toString("hex")).sort();
    const existing = this.members.get(claims.gameSessionId);
    if (existing) {
      if (existing.channel !== channel || existing.profile !== claims.profileId) throw Error("Player is already queued");
      if (JSON.stringify(existing.search) !== JSON.stringify(search)) throw Error("Close the current search before changing playlists");
      return playerCount(this.lobbies.get(existing.lobby).members.size);
    }
    if (channel.queueMember) throw Error("Close the current search first");
    return this.reserve([{ channel, authentication, authenticationToken }], playlists, channel, null, input);
  }

  joinParty(party, channel, authentication, playlists, authenticationToken, input) {
    this.prune();
    if (this.locked) return unavailable();
    const { appBuildId: build, profileId: profile, gameSessionId } = authentication.claims;
    if (!party.members.includes(profile) || party.members.length < 2) throw Error("Invalid party roster");
    if (profile !== party.leader) throw Error("Only the party leader can start matchmaking");
    if (!this.partyIsCurrent(party.id, party.groupId, party.revision, build)) throw Error("Party roster changed");
    if (!this.canQueue(authenticationToken, gameSessionId)) throw Error("The player is unavailable");
    const playlistKey = playlists.map(p => p.id.toString("hex")).sort().join(",");
    const queued = this.members.get(gameSessionId);
    if (queued?.partyGroup === party.groupId && queued.channel === channel && queued.search.join(",") === playlistKey)
      return playerCount(this.lobbies.get(queued.lobby).members.size);
    if (channel.queueMember || this.members.has(gameSessionId)) throw Error("Player is already queued");
    const entries = party.members.map(id => {
      if (id === profile) return { channel, authentication, authenticationToken };
      // Followers never search; they only hear about the match once it is allocated.
      const follower = this.findFollower?.(id, build);
      if (!follower) throw Error("A party member is unavailable");
      return { channel: { push() {} }, authentication: follower.authentication,
        authenticationToken: follower.authenticationToken, follower };
    });
    return this.reserve(entries, playlists, channel, party, input);
  }

  partyIsCurrent(id, groupId, revision, build) {
    const party = this.readParty?.(id, build);
    return party?.groupId === groupId && party?.revision === revision;
  }

  reserve(entries, playlists, except, party, input) {
    const build = entries[0].authentication.claims.appBuildId;
    const catalog = this.catalog(build);
    const search = playlists.map(p => p.id.toString("hex")).sort();
    const offered = this.playlists.forBuild(build).filter(p => p.enabled && p.playable && (!party || p.screen !== 6));
    const selected = playlists.map(playlist => offered.find(p => nativeGuid(p.id).equals(playlist.id)));
    if (!selected.length || selected.some(p => !p) || new Set(selected).size !== selected.length)
      throw Error("Unsupported playlists");
    const playable = lobby => playableModes(catalog, catalog.maps.find(m => m.key === lobby.map)).includes(lobby.mode);
    const allowsPair = (lobby, map, mode) =>
      selected.some(p => p.screen !== 6 && lobby.capacity <= p.maximumPlayers && p.modes.includes(mode) && p.maps.includes(map));
    const acceptsBallot = lobby => {
      if (lobby.ballot.state === "ready") return allowsPair(lobby, lobby.map, lobby.mode);
      const concrete = lobby.ballot.choices.filter(choice => !choice.random);
      if (!concrete.length || !concrete.every(choice => allowsPair(lobby, choice.map, choice.mode))) return false;
      return !lobby.ballot.choices.some(choice => choice.random) ||
        lobby.ballot.pool.every(item => allowsPair(lobby, item.map, item.mode));
    };
    const accepts = lobby => lobby.playlist
      ? (selected.some(p => p.id === lobby.playlist.id && p.revision === lobby.playlist.revision) ||
         (lobby.playlist.screen !== 6 && acceptsBallot(lobby)))
      : playable(lobby) && allowsPair(lobby, lobby.map, lobby.mode);
    const profiles = new Set(entries.map(entry => entry.authentication.claims.profileId));
    if (profiles.size !== entries.length || [...this.members.values()].some(member => profiles.has(member.profile)))
      throw Error("Profile is already queued");
    if (this.members.size + entries.length > this.limit) throw Error("Queued player limit reached");
    const members = entries.map(({ channel, authentication, authenticationToken, follower }) => {
      const claims = authentication.claims;
      const expires = authentication.expires;
      if (claims.appBuildId !== build || expires <= this.clock() || channel.queueMember ||
          this.members.has(claims.gameSessionId) || (party && !this.canQueue(authenticationToken, claims.gameSessionId)))
        throw Error("A party member is unavailable");
      return { channel, follower, search, build, gameSession: claims.gameSessionId, profile: claims.profileId,
        name: claims.nameOnPlatform, rating: this.rating?.(claims.profileId), p2p: Boolean(this.isP2p(claims)),
        region: this.extensions ? this.extensions.effectiveRegion(claims) : null,
        manualRegion: typeof claims.region === "string" ? claims.region : null,
        pings: claims.pings && typeof claims.pings === "object" ? claims.pings : null,
        ...(this.inputMatchmaking && input ? { input: searchInput(input) } : {}),
        expires, authentication: authenticationToken,
        ...(party ? { partyId: party.id, partyGroup: party.groupId, partyRevision: party.revision } : {}) };
    });
    // A party can run on P2P only when every member is P2P-capable; mixed parties play on Dedicated.
    const poolP2p = members.every(member => member.p2p);
    // Quick Play searches the player's region first and then every other one; any other choice of playlists stays in it.
    const region = this.extensions ? (members.find(member => !member.follower) ?? members[0]).region : null;
    const quickPlay = this.isQuickPlay(offered, selected);
    let lobby;
    for (const near of quickPlay && region ? [region, null] : [region]) {
      const lateJoined = this.onLateJoin?.(members, selected, party, near);
      if (lateJoined) return lateJoined;
      lobby = this.findLobby(members, build, poolP2p, accepts, near);
      if (lobby) break;
    }
    if (!lobby) {
      const eligible = selected.filter(p => placeTeams(members, p.maximumPlayers));
      if (!eligible.length) throw Error("The party does not fit the selected playlists");
      const playlist = eligible[this.choose(eligible.length)];
      const pool = this.pool(build, playlist.maps, playlist.modes);
      const choices = candidates(pool, this.choose);
      if (pool.length > 2) choices.push({ random: true, mapId: catalog.randomVoteId, modeId: "0".repeat(32), itemIndex: -1 });
      const { map, mode } = choices[0];
      lobby = this.create(build, mode, map, playlist.maximumPlayers, { automatic: true, playlist, choices, p2p: poolP2p, region, anyRegion: quickPlay });
    }
    if (!lobby.playlist) {
      lobby.playlist = selected.find(p => p.modes.includes(lobby.mode) && p.maps.includes(lobby.map));
      lobby.definition = this.playlists.definition(lobby.build, lobby.playlist);
      const pool = this.pool(lobby.build, lobby.playlist.maps, lobby.playlist.modes);
      const choice = pool.find(p => p.map === lobby.map && p.mode === lobby.mode);
      lobby.ballot = new Ballot([choice], pool, this.choose);
    }
    // The first player who stays in a region settles where the lobby's match runs.
    if (region && !quickPlay && (lobby.anyRegion || !lobby.region)) {
      lobby.region = region;
      lobby.anyRegion = false;
    }
    for (const member of members) {
      member.lobby = lobby.id;
      lobby.members.set(member.gameSession, member);
      this.members.set(member.gameSession, member);
      member.channel.queueMember = member;
    }
    this.openVote(lobby);
    this.notify(lobby, except);
    return playerCount(lobby.members.size);
  }

  /// Whether a search is the home screen's Quick Play. The client sends it as a custom playlist of every unranked
  /// playlist, so a player who selects all of them in the Play menu searches the same way.
  isQuickPlay(offered, selected) {
    const unranked = offered.filter(playlist => playlist.screen === 3);
    return unranked.length > 1 && unranked.every(playlist => selected.includes(playlist));
  }

  /// The fullest lobby `members` can join in `region`, or in any region without one. Dedicated lobbies take P2P players
  /// too; P2P lobbies only take P2P-capable players. A lobby of Quick Play searches alone can still move to `region`.
  findLobby(members, build, poolP2p, accepts, region) {
    const searcher = members.find(member => !member.follower) ?? members[0];
    const inRegion = lobby => !lobby.region || lobby.region.toLowerCase() === region?.toLowerCase();
    const ping = lobby => this.extensions ? this.extensions.pingForRegion(searcher.pings, lobby.region) : 0;
    return [...this.lobbies.values()]
      .filter(lobby => lobby.build === build && (!lobby.p2p || poolP2p) && (!region || inRegion(lobby) || lobby.anyRegion) &&
        accepts(lobby) && inputsAgree([...lobby.members.values(), ...members]) && placeTeams([...lobby.members.values(), ...members], lobby.capacity))
      .map(lobby => ({ lobby, near: inRegion(lobby), ping: ping(lobby) }))
      .sort((a, b) => (b.near - a.near) || (a.near || a.ping === b.ping ? 0 : a.ping - b.ping) ||
        (b.lobby.members.size - a.lobby.members.size) ||
        ((Boolean(b.lobby.p2p) === poolP2p) - (Boolean(a.lobby.p2p) === poolP2p)))[0]?.lobby;
  }

  /// The lobby first gathers players ("Creating match"), then they vote. Returns whether the vote opened.
  openVote(lobby) {
    if (lobby.ballot.state !== "waiting") return false;
    if (lobby.playlist?.screen === 6 || !lobby.members.size || lobby.members.size < this.minimumPlayers(lobby)) {
      delete lobby.gatheringSince;
      return false;
    }
    const now = this.clock();
    lobby.gatheringSince ??= now;
    const wait = lobby.members.size >= lobby.capacity ? Math.min(FULL_LOBBY_WAIT_MS, this.playerWaitMs) : this.playerWaitMs;
    if (now - lobby.gatheringSince < wait) return false;
    lobby.ballot.start(now, this.votingMs);
    return true;
  }

  notify(lobby, except) {
    if (!lobby.members.size) return;
    const response = playerCount(lobby.members.size);
    const snapshot = this.frontend(lobby);
    for (const member of lobby.members.values()) {
      if (member.channel !== except) member.channel.push(response);
      this.publish(member.gameSession, snapshot);
    }
  }

  leave(channel) {
    const member = channel.queueMember;
    if (!member || this.members.get(member.gameSession) !== member) return;
    const lobby = this.lobbies.get(member.lobby);
    const leaving = member.partyId ? [...lobby.members.values()].filter(peer => peer.partyId === member.partyId) : [member];
    for (const peer of leaving) {
      delete peer.channel.queueMember;
      this.members.delete(peer.gameSession);
      lobby.members.delete(peer.gameSession);
      lobby.ballot.votes.delete(peer.gameSession);
      this.publish(peer.gameSession, null);
      if (peer !== member) peer.channel.push(unavailable());
    }
    if (!lobby.members.size && lobby.automatic) this.lobbies.delete(lobby.id);
    else {
      if (!lobby.members.size) {
        lobby.playlist = null;
        lobby.definition = null;
        const own = this.pool(lobby.build, [lobby.map], [lobby.mode], true);
        lobby.ballot = new Ballot(own, own, this.choose);
      }
      this.notify(lobby);
    }
  }

  /// Ends a queued player's search, with its party's.
  drop(member) {
    this.leave(member.channel);
    member.channel.push(unavailable());
  }

  edit(id, mode, map, capacity) {
    this.prune();
    const lobby = this.lobbies.get(id);
    if (!lobby) throw Error("Unknown lobby");
    const plan = this.plan(lobby.build, mode, map, capacity);
    if (capacity < lobby.members.size) throw Error("Capacity is smaller than the current roster");
    if (!placeTeams([...lobby.members.values()], capacity)) throw Error("The roster cannot fit without splitting a party");
    if (lobby.playlist && capacity < lobby.playlist.minimumPlayers) throw Error("Capacity is smaller than the playlist's minimum player count");
    if (lobby.playlist?.screen === 6 && capacity > 6) throw Error("A versus-bots lobby holds at most six human players");
    if (lobby.playlist?.screen === 6 && (!lobby.playlist.maps.includes(map) || !lobby.playlist.modes.includes(mode)))
      throw Error("The plan must stay within the versus-bots playlist pool");
    if (lobby.map !== map || lobby.mode !== mode) {
      let choice = lobby.ballot.pool.find(item => item.map === map && item.mode === mode);
      if (!choice) {
        choice = this.pool(lobby.build, [map], [mode], true)[0];
        if (lobby.definition) {
          if (lobby.definition.items.length >= 256) throw Error("Playlist item limit reached");
          choice.itemIndex = lobby.definition.items.length;
          const name = this.catalog(lobby.build).maps.find(m => m.key === map).name;
          lobby.definition.items.push({ map: choice.mapId, mode: choice.modeId, variant: choice.variant, name });
          lobby.ballot.pool.push(choice);
        } else { lobby.ballot = new Ballot([choice], [choice], this.choose); }
      }
      lobby.ballot.pin(choice);
    }
    Object.assign(lobby, plan);
    delete lobby.selectedAt;
    delete lobby.startError;
    this.notify(lobby);
    return this.view(lobby);
  }

  cancel(id) {
    const lobby = this.lobbies.get(id);
    if (!lobby) throw Error("Unknown lobby");
    this.lobbies.delete(id);
    for (const member of lobby.members.values()) {
      this.members.delete(member.gameSession);
      delete member.channel.queueMember;
      member.channel.push(unavailable());
      this.publish(member.gameSession, null);
    }
    return { id, cancelled: true };
  }

  prune() {
    const now = this.clock();
    for (const lobby of this.lobbies.values()) if (lobby.expires <= now) this.cancel(lobby.id);
    for (const member of this.members.values()) {
      const current = member.partyId
        ? this.partyIsCurrent(member.partyId, member.partyGroup, member.partyRevision, member.build) &&
          this.canQueue(member.authentication, member.gameSession) && member.follower?.connected() !== false
        : !this.playerParty?.(member.profile, member.build);
      if (current && member.expires > now) continue;
      this.leave(member.channel);
      member.channel.push(unavailable());
    }
    for (const lobby of this.lobbies.values()) if (this.openVote(lobby)) this.notify(lobby);
    for (const lobby of this.lobbies.values()) if (lobby.ballot.state === "voting" && lobby.ballot.deadline <= now) {
      Object.assign(lobby, this.selectedPlan(lobby, lobby.ballot.finish()));
      this.notify(lobby);
    }
  }

  /** The playable map and mode pairs of `maps` × `modes`; with `any`, every compatible pair (the host's lobby editor). */
  pool(build, maps, modes, any = false) {
    const catalog = this.catalog(build);
    const hosts = map => any ? (isDisabled(catalog, "maps", map.key) ? [] : map.modes.filter(mode => !isDisabled(catalog, "modes", mode))) : playableModes(catalog, map);
    return maps.flatMap(map => modes.filter(mode => hosts(catalog.maps.find(m => m.key === map)).includes(mode))
      .map(key => {
        const mode = catalog.modes.find(m => m.key === key);
        return { map, mode: key, random: false, mapId: catalog.maps.find(m => m.key === map).id, modeId: mode.id, variant: mode.variantType ?? 0 };
      }))
      .map((item, itemIndex) => ({ ...item, itemIndex }));
  }

  selectedPlan(lobby, choice) { return this.plan(lobby.build, choice.mode, choice.map, lobby.capacity); }

  startVoting(id) {
    this.prune();
    const lobby = this.lobbies.get(id);
    if (!lobby) throw Error("Unknown lobby");
    if (lobby.playlist?.screen === 6) throw Error("Versus-bots allocation is not implemented");
    if (!lobby.members.size) throw Error("At least one player must be queued");
    lobby.ballot.start(this.clock(), this.votingMs);
    this.notify(lobby);
    return this.view(lobby);
  }

  finishVoting(id, index) {
    this.prune();
    const lobby = this.lobbies.get(id);
    if (!lobby) throw Error("Unknown lobby");
    Object.assign(lobby, this.selectedPlan(lobby, lobby.ballot.finish(index)));
    this.notify(lobby);
    return this.view(lobby);
  }

  vote(gameSession, map, mode, itemIndex) {
    this.prune();
    const member = this.members.get(gameSession);
    if (!member) throw Error("The player is not queued");
    const lobby = this.lobbies.get(member.lobby);
    lobby.ballot.vote(gameSession, map, mode, itemIndex);
    this.notify(lobby);
    return { accepted: true };
  }

  frontend(lobby) {
    const catalog = this.catalog(lobby.build);
    const playlist = { ...lobby.definition, items: [...lobby.definition.items], maximumPlayers: lobby.capacity };
    const mode = catalog.modes.find(m => m.key === lobby.mode);
    return { id: lobby.id, playlist,
      selected: lobby.ballot.state === "ready" ? { map: catalog.maps.find(m => m.key === lobby.map).id,
        mode: mode.id, variant: mode.variantType ?? 0 } : null, ...lobby.ballot.snapshot(this.clock()) };
  }

  watch(gameSession, callback) {
    if (this.watchers.size >= this.limit && !this.watchers.has(gameSession)) throw Error("Lobby watcher limit reached");
    const callbacks = this.watchers.get(gameSession) ?? new Set();
    if (callbacks.size >= 2) throw Error("Lobby watcher limit reached");
    callbacks.add(callback);
    this.watchers.set(gameSession, callbacks);
    const member = this.members.get(gameSession);
    callback(member ? this.frontend(this.lobbies.get(member.lobby)) : null);
    return () => {
      callbacks.delete(callback);
      if (callbacks.size || this.watchers.get(gameSession) !== callbacks) return;
      this.watchers.delete(gameSession);
      const departed = this.departures.get(gameSession);
      this.departures.delete(gameSession);
      departed?.();
    };
  }

  /// Whether the player's game is in a menu world, whose server watches the lobby.
  inMenu(gameSession) { return this.watchers.has(gameSession); }

  /// Tells the player's game to leave the menu for its match and runs `send` once it has. A client that is
  /// assigned a match while it is still connected to the menu forgets its playlist, and one that is assigned it in
  /// the moment it leaves never joins. Without a menu to leave, `send` runs at once.
  afterDeparture(gameSession, send) {
    if (!this.inMenu(gameSession)) { send(); return; }
    const timer = setTimeout(() => { this.departures.delete(gameSession); send(); }, this.departure.timeoutMs);
    this.departures.set(gameSession, () => {
      clearTimeout(timer);
      setTimeout(send, this.departure.settleMs);
    });
    this.publish(gameSession, { depart: true });
  }

  publish(gameSession, snapshot) { for (const callback of this.watchers.get(gameSession) ?? []) callback(snapshot); }

  view(lobby) {
    const minimumPlayers = this.minimumPlayers(lobby);
    return { id: lobby.id, build: lobby.build, ...lobby.ballot.snapshot(this.clock()), ready: lobby.ballot.state === "ready" && lobby.members.size >= minimumPlayers,
      minimumPlayers, playlist: lobby.playlist?.name ?? null, mode: lobby.mode, map: lobby.map,
      capacity: lobby.capacity, automatic: lobby.automatic, p2p: Boolean(lobby.p2p), expires: lobby.expires,
      players: [...lobby.members.values()].map(member => ({ profile: member.profile, name: member.name,
        ...(member.partyId ? { partyId: member.partyId, partyRevision: member.partyRevision } : {}) })) };
  }

  snapshot() {
    this.prune();
    // Loading profiles stay in the proxy; consoles see which of a map's modes can be allocated.
    return { catalogs: CATALOGS.map(c => ({ ...c, playlists: this.playlists ? this.playlists.forBuild(c.build) : c.playlists,
      maps: c.maps.map(map => { const { loading, ...shown } = map; return { ...shown, playable: playableModes(c, map) }; }) })),
      lobbies: [...this.lobbies.values()].map(lobby => this.view(lobby)) };
  }
}

module.exports = { Matchmaking };
