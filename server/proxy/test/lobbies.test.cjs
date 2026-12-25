"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { Playlists } = require("../src/playlists.cjs");
const hostPlaylists = new Playlists(require("node:path").resolve(__dirname, "../../server.ini"));
const { Matchmaking } = require("../src/matchmaking.cjs");
const { CATALOGS, nativeGuid } = require("../src/match-catalog.cjs");
const { handleMatch, parseMatchRequest, PRACTICE_PLAYLIST } = require("../src/services/match.cjs");
const { Reader, string } = require("../src/wire.cjs");
const { authResponse } = require("../src/services/auth.cjs");
const { ticketKey, issueTicket } = require("../src/tickets.cjs");

function setup(limit = 32, bots = false, playerWaitMs = 0) {
  let now = 1000;
  const maker = new Matchmaking({ playlists: hostPlaylists, limit, lobbyMs: 60000, playerWaitMs, bots, clock: () => now });
  const join = (id, build = "main_1963", selected = [0]) => {
    const channel = { responses: [], push(data) { this.responses.push(data.toString("hex")); } };
    const authentication = { claims: { appBuildId: build, gameSessionId: `game-${id}`, profileId: `profile-${id}`,
      nameOnPlatform: `Player ${id}` }, expires: 100000 };
    const playlists = selected.map(index => ({ id: nativeGuid(CATALOGS.find(c => c.build === build).modes[index].playlist) }));
    const response = maker.join(channel, authentication, playlists);
    return { channel, authentication, playlists, response };
  };
  return { maker, join, advance(value) { now += value; } };
}

test("a shared lobby pushes native player counts, without granting a gameplay server", () => {
  const { maker, join } = setup();
  const a = join(1), b = join(2);
  assert.equal(a.response.toString("hex"), "040201");
  assert.equal(b.response.toString("hex"), "040202");
  assert.deepEqual(a.channel.responses, ["040202"]);
  const view = maker.snapshot();
  assert.equal(view.lobbies.length, 1);
  assert.equal(view.lobbies[0].state, "voting");
  assert.equal(view.lobbies[0].players.length, 2);
  assert(!JSON.stringify(view).includes("game-1"));
  maker.leave(b.channel);
  assert.deepEqual(a.channel.responses, ["040202", "040201"]);
  maker.leave(b.channel);
  assert.equal(maker.members.size, 1);
  assert.equal(maker.snapshot().lobbies.length, 1);
  maker.leave(a.channel);
  assert.deepEqual(maker.snapshot().lobbies, []);
});

test("a lobby gathers players before its vote: 30 seconds, or 2 once it is full", () => {
  const { maker, join, advance } = setup(32, true, 30000);
  const state = () => maker.snapshot().lobbies[0].state;
  join(1);
  assert.equal(state(), "waiting");
  advance(29999);
  join(2);
  assert.equal(state(), "waiting", "another player does not restart the wait");
  advance(1);
  assert.equal(state(), "voting");

  const full = setup(32, true, 30000);
  Array.from({ length: 12 }, (_, i) => full.join(i));
  const lobby = () => full.maker.snapshot().lobbies[0];
  assert.equal(lobby().players.length, 12);
  full.advance(1999);
  assert.equal(lobby().state, "waiting");
  full.advance(1);
  assert.equal(lobby().state, "voting");

  // The wait starts again for a lobby that lost its players.
  const left = setup(32, false, 30000);
  left.join(1);
  const second = left.join(2);
  left.advance(20000);
  left.maker.leave(second.channel);
  left.maker.prune();
  left.join(3);
  left.advance(20000);
  assert.equal(left.maker.snapshot().lobbies[0].state, "waiting");
  left.advance(10000);
  assert.equal(left.maker.snapshot().lobbies[0].state, "voting");
});

test("with bots a lone Season 3 player starts the vote; Season 2 still waits for a second player", () => {
  const { maker, join } = setup(32, true);
  join(1);
  join(2, "s02_65");
  const lobbies = maker.snapshot().lobbies;
  const season3 = lobbies.find(lobby => lobby.build === "main_1963"), season2 = lobbies.find(lobby => lobby.build === "s02_65");
  assert.equal(season3.state, "voting");
  assert.equal(season3.minimumPlayers, 1);
  assert.equal(season2.state, "waiting");
});

test("client builds and incompatible selected modes never share lobbies", () => {
  const { maker, join } = setup();
  join(1); join(2, "s02_65"); join(3, "main_1963", [1]);
  assert.equal(maker.snapshot().lobbies.length, 3);
  join(4, "main_1963", [0, 1]);
  assert.equal(maker.snapshot().lobbies[0].players.length, 2);
});

test("waiting matchmaking prefers the eligible lobby with the most real players", () => {
  const { maker, join } = setup();
  join(1, "main_1963", [0]);
  join(2, "main_1963", [1]);
  join(3, "main_1963", [1]);
  const c4 = join(4, "main_1963", [0, 1]);
  const lobbies = maker.snapshot().lobbies;
  const full = lobbies.find(l => l.players.length === 3);
  assert(full, "joiner picked the 2-player lobby over the 1-player lobby");
  assert(full.players.some(p => p.profile === "profile-4"));
  maker.leave(c4.channel);
});

test("multi-mode playlists share compatible waiting lobbies without forcing unwanted modes", () => {
  const { maker } = setup();
  const offered = hostPlaylists.forBuild("main_1963").filter(p => p.enabled && p.playable && p.screen !== 6);
  const single = offered.find(p => p.modes.length === 1);
  const multi = offered.find(p => p.id !== single.id && p.modes.length > 1 && p.modes.includes(single.modes[0]) &&
    single.maps.every(m => p.maps.includes(m)));
  assert(single && multi, "Season 3 has both a single-mode playlist and a superset multi-mode playlist");

  const queue = (id, playlist) => {
    const channel = { responses: [], push(data) { this.responses.push(data.toString("hex")); } };
    const auth = { claims: { appBuildId: "main_1963", gameSessionId: `g-${id}`, profileId: `p-${id}`, nameOnPlatform: `P${id}` }, expires: 100000 };
    maker.join(channel, auth, [{ id: nativeGuid(playlist.id) }]);
    return channel;
  };

  // Multi-mode searcher joins an existing single-mode lobby whose entire pool is allowed.
  const c1 = queue(1, single);
  const c2 = queue(2, multi);
  assert.equal(maker.snapshot().lobbies.length, 1);
  assert.equal(maker.snapshot().lobbies[0].players.length, 2);
  maker.leave(c1);
  maker.leave(c2);
  assert.equal(maker.snapshot().lobbies.length, 0);

  // Single-mode searcher does NOT join a multi-mode lobby while incompatible modes can still win the vote.
  const c3 = queue(3, multi);
  const multiLobby = maker.snapshot().lobbies[0];
  const hasOther = maker.lobbies.get(multiLobby.id).ballot.choices.some(c => c.random || c.mode !== single.modes[0]);
  if (hasOther) {
    const c4 = queue(4, single);
    assert.equal(maker.snapshot().lobbies.length, 2);
    maker.leave(c4);
  }
  // Once the multi-mode lobby locks onto a map+mode inside the single-mode playlist, the single-mode player joins it.
  maker.edit(multiLobby.id, single.modes[0], single.maps[0], single.maximumPlayers);
  const c5 = queue(5, single);
  assert.equal(maker.snapshot().lobbies.length, 1);
  assert.equal(maker.snapshot().lobbies[0].players.length, 2);
  maker.leave(c3);
  maker.leave(c5);
});

test("host-created capacity, atomic planning, cancellation and expiry bound the queue", () => {
  const { maker, join, advance } = setup(3);
  const first = maker.create("main_1963", "tdm", "arena", 2);
  const a = join(1); join(2); join(3);
  assert.equal(maker.snapshot().lobbies.length, 2);
  assert.throws(() => join(4), /limit/);
  const before = maker.view(first);
  for (const plan of [["missing", "arena", 4], ["tdm", "missing", 4], ["tdm", "arena", 3], ["tdm", "arena", 0]])
    assert.throws(() => maker.edit(first.id, ...plan));
  assert.deepEqual(maker.view(first), before);
  maker.edit(first.id, "tdm", "arena", 4);
  assert.equal(maker.view(first).state, "voting", "changing only capacity keeps the ballot open");
  maker.edit(first.id, "occupy", "echelon-hq", 4);
  assert.equal(maker.view(first).state, "ready");
  assert.equal(maker.view(first).mode, "occupy");
  maker.cancel(first.id);
  assert.equal(a.channel.responses.at(-1), "04010b");
  assert.equal(a.channel.queueMember, undefined);
  maker.leave(a.channel);
  advance(60000);
  assert.deepEqual(maker.snapshot().lobbies, []);
  assert.equal(maker.members.size, 0);
});

test("queue membership belongs to its authenticated channel and a stale close cannot remove a new search", () => {
  const { maker, join } = setup();
  const a = join(1);
  assert.equal(maker.join(a.channel, a.authentication, a.playlists).toString("hex"), "040201");
  assert.throws(() => maker.join({ push() {} }, a.authentication, a.playlists), /already queued/);
  const duplicate = { ...a.authentication, claims: { ...a.authentication.claims, gameSessionId: "another-game" } };
  assert.throws(() => maker.join({ push() {} }, duplicate, a.playlists), /already queued/);
  maker.leave(a.channel);
  const b = join(1);
  maker.leave(a.channel);
  assert.equal(maker.members.size, 1);
  assert(b.channel.queueMember);
  b.authentication.expires = 0;
  b.channel.queueMember.expires = 0;
  maker.prune();
  assert.equal(maker.members.size, 0);
  assert.equal(b.channel.responses.at(-1), "04010b");
  assert.deepEqual(maker.snapshot().lobbies, []);
});

test("an automatic lobby releases its slot after the last player leaves", () => {
  const { maker, join } = setup(1);
  const first = join(1);
  const id = maker.snapshot().lobbies[0].id;
  assert.equal(maker.snapshot().lobbies[0].automatic, true);
  maker.leave(first.channel);
  const second = join(2);
  assert.notEqual(maker.snapshot().lobbies[0].id, id);
  maker.leave(first.channel);
  assert.equal(maker.members.size, 1);
  maker.leave(second.channel);
  assert.deepEqual(maker.snapshot().lobbies, []);
});

test("a host-created lobby remains available when its last player leaves", () => {
  const { maker, join } = setup();
  const lobby = maker.create("main_1963", "tdm", "arena", 4);
  const first = join(1);
  maker.leave(first.channel);
  const snapshot = maker.snapshot();
  assert.equal(snapshot.lobbies.length, 1);
  assert.equal(snapshot.lobbies[0].id, lobby.id);
  assert.equal(snapshot.lobbies[0].automatic, false);
  assert.deepEqual(snapshot.lobbies[0].players, []);
  join(2);
  assert.equal(maker.snapshot().lobbies[0].id, lobby.id);
});

for (const catalog of CATALOGS) test(`${catalog.name} joins authenticate the participant before queuing`, () => {
  const key = ticketKey("11".repeat(32));
  const captured = Buffer.from(fs.readFileSync(path.join(__dirname, `fixtures/${catalog.name}-practice-request.hex`), "utf8").trim(), "hex");
  const original = parseMatchRequest(captured, catalog.build);
  const authentication = { claims: { appBuildId: catalog.build, gameSessionId: "game-session", profileId: "12345678-1234-5678-9012-345678901234",
    userId: original.participants[0].identity.toString("ascii"), nameOnPlatform: "Verified name" }, expires: Date.now() + 60000 };
  const token = issueTicket(key, "mm", catalog.build, "A".repeat(43));
  const marker = captured.indexOf(Buffer.from("C".repeat(64))) - 1;
  const body = Buffer.concat([captured.subarray(0, marker), string(token), captured.subarray(marker + 65)]);
  nativeGuid(catalog.modes[0].playlist).copy(body, body.indexOf(PRACTICE_PLAYLIST));
  const matchmaking = new Matchmaking({ playlists: hostPlaylists, limit: 32, lobbyMs: 60000, playerWaitMs: 0 });
  const tokens = new Map([["A".repeat(43), authentication]]);
  const channel = { push() {} };
  const options = { key, matchmaking };
  const result = handleMatch(0, body, channel, tokens, options);
  assert.equal(result.event, "match-queued");
  assert.equal(result.response.toString("hex"), "040201");
  assert.equal(matchmaking.snapshot().lobbies[0].players[0].name, "Verified name");
  matchmaking.leave(channel);
  const forged = Buffer.from(body);
  forged[forged.indexOf(original.participants[0].identity)] = 0x78;
  assert.equal(handleMatch(0, forged, channel, tokens, options).event, "match-request-rejected");
  assert.equal(matchmaking.members.size, 0);
});

test("a renewed proxy login can queue with the ticket from its still-open menu world", () => {
  const key = ticketKey("11".repeat(32)), build = "main_1963";
  const captured = Buffer.from(fs.readFileSync(path.join(__dirname, "fixtures/season3-practice-request.hex"), "utf8").trim(), "hex");
  const request = parseMatchRequest(captured, build);
  const identity = request.participants[0].identity.toString("ascii");
  const claims = { appBuildId: build, profileId: identity, userId: identity, sessionId: "backend-session",
    gameSessionId: "game-session", nameOnPlatform: "Verified name", exp: Math.floor(Date.now() / 1000) + 300 };
  const issuedTokens = new Map();
  let validProof = "initial";
  const verify = proof => proof === validProof;
  const login = (ticket, currentClaims) => {
    const response = new Reader(authResponse({ ticket, claims: currentClaims, permissions: Buffer.alloc(9), locales: [] },
      issuedTokens, key, 32, verify));
    response.number(); // Frame length.
    assert.equal(response.number(), 1);
    assert.equal(response.number(), 0);
    return response.string(1023);
  };
  const original = login(validProof, claims);
  const originalSession = issuedTokens.get(original);
  const ticket = issueTicket(key, "mm", build, original);
  validProof = "renewed";
  const renewed = login(validProof, { ...claims, exp: claims.exp + 3600 });
  assert.equal(issuedTokens.get(renewed), originalSession, "open channels keep their renewed session");
  assert.equal(originalSession.expires, (claims.exp + 3600) * 1000);
  assert.equal(issuedTokens.size, 2);

  const marker = captured.indexOf(Buffer.from("C".repeat(64))) - 1;
  const body = Buffer.concat([captured.subarray(0, marker), string(ticket), captured.subarray(marker + 65)]);
  nativeGuid(CATALOGS[0].modes[0].playlist).copy(body, body.indexOf(PRACTICE_PLAYLIST));
  const withLogin = token => Buffer.concat([string(token), body.subarray(1 + request.authentication.token.length)]);
  const matchmaking = new Matchmaking({ playlists: hostPlaylists, limit: 32, lobbyMs: 60000, playerWaitMs: 0 });
  const options = { key, matchmaking };
  const channel = { push() {} };
  assert.equal(handleMatch(0, withLogin(renewed), channel, issuedTokens, options).event, "match-queued");
  matchmaking.leave(channel);

  const anotherGame = login(validProof, { ...claims, gameSessionId: "another-game" });
  assert.equal(handleMatch(0, withLogin(anotherGame), channel, issuedTokens, options).fields.reason, "invalid-matchmaking-token");
  assert.equal(handleMatch(0, withLogin(renewed), channel, issuedTokens, options).fields.reason, "invalid-session");
  validProof = null;
  assert.equal(issuedTokens.get(anotherGame).expires, 0, "revoking the backend proof still invalidates the login");
});

test("closing a native service channel or its socket removes its queue membership", () => {
  const { EventEmitter } = require("node:events");
  const { serveMain } = require("../src/multiplexer.cjs");
  const { packet, varint } = require("../src/wire.cjs");
  const { lz4Literal } = require("../src/lz4.cjs");
  const key = ticketKey("11".repeat(32)), build = "main_1963";
  const captured = Buffer.from(fs.readFileSync(path.join(__dirname, "fixtures/season3-practice-request.hex"), "utf8").trim(), "hex");
  const request = parseMatchRequest(captured, build);
  const identity = request.participants[0].identity.toString("ascii");
  const authentication = { claims: { appBuildId: build, profileId: identity, userId: identity,
    gameSessionId: "socket-game", nameOnPlatform: "Socket player" }, expires: Date.now() + 60000 };
  const marker = captured.indexOf(Buffer.from("C".repeat(64))) - 1;
  const body = Buffer.concat([captured.subarray(0, marker), string(issueTicket(key, "mm", build, "A".repeat(43))), captured.subarray(marker + 65)]);
  nativeGuid(CATALOGS[0].modes[0].playlist).copy(body, body.indexOf(PRACTICE_PLAYLIST));
  for (const disconnect of [false, true]) {
    const socket = new EventEmitter();
    socket.write = () => true;
    socket.destroy = () => { socket.destroyed = true; socket.emit("close"); };
    const matchmaking = new Matchmaking({ playlists: hostPlaylists, limit: 32, lobbyMs: 60000, playerWaitMs: 0 });
    const state = { issuedTokens: new Map([["A".repeat(43), authentication]]), matches: new Map(), groupChannels: new Set(), profileChannels: new Set(), matchmaking };
    const errors = [];
    serveMain(socket, { state, settings: { matchKey: key }, log: (event, fields) => {
      if (event.endsWith("error")) errors.push(fields);
    } });
    socket.emit("data", lz4Literal(packet(0, Buffer.concat([varint(1), string("pvp_match"), string("revival-local-pvp_match")]))));
    const nested = packet(0, body);
    socket.emit("data", lz4Literal(packet(3, Buffer.concat([varint(1), varint(nested.length), nested]))));
    assert.equal(matchmaking.members.size, 1);
    if (disconnect) socket.destroy();
    else socket.emit("data", lz4Literal(packet(2, varint(1))));
    assert.equal(matchmaking.members.size, 0);
    assert.deepEqual(matchmaking.snapshot().lobbies, []);
    assert.deepEqual(errors, []);
  }
});
