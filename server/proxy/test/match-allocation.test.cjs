"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { randomUUID } = require("node:crypto");
const { Matchmaking } = require("../src/matchmaking.cjs");
const { MatchAllocations } = require("../src/match-allocation.cjs");
const { Playlists } = require("../src/playlists.cjs");
const { CATALOGS, nativeGuid } = require("../src/match-catalog.cjs");
const { verifyTicket } = require("../src/tickets.cjs");
const { Reader, nativeUuid } = require("../src/wire.cjs");
const { handleGroup, serverPlayTokenResponse } = require("../src/services/group.cjs");
const key = Buffer.alloc(32, 0x23);

function setup(build = "main_1963") {
  let now = Date.now();
  const clock = () => now, matches = new Map(), issuedTokens = new Map();
  const maker = new Matchmaking({ playlists: new Playlists(require("node:path").resolve(__dirname, "../../server.ini")),
    limit: 8, lobbyMs: 120000, clock, choose: () => 0 });
  const groupChannels = new Set();
  const allocator = new MatchAllocations({ matchmaking: maker, matches, issuedTokens, key, groupChannels,
    gameServer: { address: "192.0.2.17", port: build === "main_1963" ? 20003 : 20002, connectionType: 1 }, clock });
  const lobby = maker.create(build, "tdm", "arena", 12);
  function join() {
    const token = randomUUID().replaceAll("-", "");
    const claims = { sid: randomUUID(), gameSessionId: randomUUID(), profileId: randomUUID(), appBuildId: build,
      nameOnPlatform: `Player ${issuedTokens.size + 1}` };
    const session = { claims, expires: now + 120000 };
    issuedTokens.set(token, session);
    const channel = { responses: [], push(data) { this.responses.push(data); } };
    const list = CATALOGS.find(c => c.build === build).modes.find(m => m.key === "tdm");
    maker.join(channel, session, [{ id: nativeGuid(list.playlist) }], token);
    return { token, claims, session, channel };
  }
  return { maker, allocator, matches, issuedTokens, groupChannels, lobby, join, advance(ms) { now += ms; } };
}

for (const build of ["s02_65", "main_1963"]) test(`${build}: a frozen roster receives individual signed tickets for one instance`, () => {
  const f = setup(build), players = [f.join(), f.join(), f.join(), f.join()];
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  assert.equal(f.maker.lobbies.size, 0);
  assert.equal(f.maker.members.size, 0);
  assert.deepEqual(match.players.map(p => p.team), [0, 1, 0, 1]);
  assert.deepEqual(match.players.map(p => p.slot), [0, 0, 1, 1]);
  const tickets = new Set();
  for (const p of players) {
    const handoff = f.matches.get(p.claims.gameSessionId);
    assert.equal(handoff.instance, `match_${match.id}`);
    assert.equal(handoff.match.id, match.id);
    const info = new Reader(handoff.gameInfo);
    info.bytes(info.number());
    info.string(63); info.number(); info.number();
    assert.deepEqual(info.bytes(16), nativeUuid(match.id), "players share the native chat session UUID");
    assert.equal(handoff.match.rosterSize, 4, "the loaded roster is independent of the twelve available slots");
    assert(verifyTicket(key, handoff.ticket, `match-${match.id}`, build, p.token));
    assert(!verifyTicket(key, handoff.ticket, `match-${randomUUID()}`, build, p.token));
    assert(!verifyTicket(key, handoff.ticket, `match-${match.id}`, build, "different-login"));
    tickets.add(handoff.ticket);
    const frame = new Reader(p.channel.responses.at(-1));
    assert.equal(frame.number() >> 1, frame.data.length - frame.offset);
    assert.equal(frame.number(), 3, "native assignment opcode");
    assert.equal(p.channel.queueMember, undefined);
    f.maker.leave(p.channel);
    assert.equal(f.matches.get(p.claims.gameSessionId), handoff, "a stale queue close cannot revoke the match");
  }
  assert.equal(tickets.size, players.length);
  const publicView = JSON.stringify(f.allocator.snapshot());
  for (const p of players) assert(!publicView.includes(p.token) && !publicView.includes(p.claims.gameSessionId));
  assert.throws(() => f.allocator.start(f.lobby.id), /Unknown waiting lobby/);
});

test("allocation is atomic when a login expires, and a solo start requires explicit force", () => {
  const f = setup(), a = f.join();
  f.maker.startVoting(f.lobby.id);
  f.maker.finishVoting(f.lobby.id);
  assert.throws(() => f.allocator.start(f.lobby.id), /Not enough/);
  const b = f.join();
  b.session.expires = 0;
  assert.throws(() => f.allocator.start(f.lobby.id), /expired/);
  assert.equal(f.matches.size, 0);
  assert.equal(f.allocator.running.size, 0);
  assert.equal(f.maker.members.size, 2);
  f.maker.leave(b.channel);
  assert.equal(f.allocator.start(f.lobby.id, true).players.length, 1);
  assert(f.matches.has(a.claims.gameSessionId));
});

test("automatic handoff allows winner publication; unsupported maps remain in the lobby", () => {
  const f = setup(); f.join(); f.join();
  f.maker.finishVoting(f.lobby.id);
  f.allocator.tick();
  f.advance(1999); f.allocator.tick(); assert.equal(f.matches.size, 0);
  f.advance(1); f.allocator.tick(); assert.equal(f.matches.size, 2);
  const g = setup(); g.join(); g.join();
  g.maker.edit(g.lobby.id, "capture-the-flag", "arena", 12);
  assert.match(g.allocator.reason(g.lobby), /not been reconstructed/);
  g.advance(3000); g.allocator.tick(); assert.equal(g.matches.size, 0);
});

test("Escort is playable with its own objectives on Jorvik", () => {
  const f = setup();
  f.join();
  f.join();
  f.maker.edit(f.lobby.id, "escort", "jorvik", 12);
  f.lobby.ballot.pin(f.lobby.ballot.choices[0]);
  const catalog = f.maker.snapshot().catalogs.find(c => c.build === "main_1963");
  assert(catalog.maps.find(map => map.key === "jorvik").playable.includes("escort"));
  const match = f.allocator.start(f.lobby.id);
  assert.equal(match.mode, "escort");
  assert.equal(match.map, "jorvik");
});

test("Occupy is playable with its own objectives on Air & Space", () => {
  const f = setup();
  f.join();
  f.join();
  f.maker.edit(f.lobby.id, "occupy", "air-space", 12);
  f.lobby.ballot.pin(f.lobby.ballot.choices[0]);
  const catalog = f.maker.snapshot().catalogs.find(c => c.build === "main_1963");
  assert(catalog.maps.find(map => map.key === "air-space").playable.includes("occupy"));
  const match = f.allocator.start(f.lobby.id);
  assert.equal(match.mode, "occupy");
  assert.equal(match.map, "air-space");
});

test("Hot Shot is playable on Arena", () => {
  const f = setup();
  f.join();
  f.join();
  f.maker.edit(f.lobby.id, "hot-shot", "arena", 12);
  f.lobby.ballot.pin(f.lobby.ballot.choices[0]);
  const catalog = f.maker.snapshot().catalogs.find(c => c.build === "main_1963");
  assert(catalog.maps.find(map => map.key === "arena").playable.includes("hot-shot"));
  const match = f.allocator.start(f.lobby.id);
  assert.equal(match.mode, "hot-shot");
  assert.equal(match.map, "arena");
});

test("match leases track gameplay, reject foreign reports and release empty or abandoned matches", () => {
  const f = setup(), a = f.join(), b = f.join();
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  assert.throws(() => f.allocator.report(randomUUID(), match.id, "playing"), /Unknown/);
  assert.throws(() => f.allocator.report(a.claims.gameSessionId, randomUUID(), "playing"), /Unknown/);
  f.allocator.report(a.claims.gameSessionId, match.id, "playing");
  f.allocator.report(b.claims.gameSessionId, match.id, "loading");
  assert.throws(() => f.allocator.report(a.claims.gameSessionId, match.id, "loading"), /cannot return/);
  f.advance(40000);
  f.allocator.report(a.claims.gameSessionId, match.id, "playing");
  f.advance(21000); f.allocator.prune();
  assert(!f.matches.has(b.claims.gameSessionId));
  assert(f.matches.has(a.claims.gameSessionId));
  f.allocator.report(a.claims.gameSessionId, match.id, "left");
  assert.equal(f.allocator.snapshot()[0].state, "failed", "a failed load stays visible briefly");
  f.advance(60000);
  assert.deepEqual(f.allocator.snapshot(), []);
  assert.equal(f.matches.size, 0);
});

test("a left report lands even after return-to-menu already cleared the assignment", () => {
  const f = setup(), a = f.join(), b = f.join();
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  f.allocator.report(a.claims.gameSessionId, match.id, "playing");
  // Return-to-menu clears the group assignment before the game server reports the exit on session end.
  f.matches.delete(a.claims.gameSessionId);
  assert.throws(() => f.allocator.report(a.claims.gameSessionId, match.id, "playing"), /no longer current/,
    "a non-left report still requires a current assignment");
  f.allocator.report(a.claims.gameSessionId, match.id, "left");  // succeeds despite the cleared entry
  assert.throws(() => f.allocator.report(a.claims.gameSessionId, match.id, "left"), /Unknown active match member/,
    "the roster recorded the exit, so a repeat is rejected");
  assert.ok(b);
});

test("loaded players keep their lease during selection and while waiting for another client", () => {
  const f = setup(), a = f.join(), b = f.join();
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  f.allocator.report(a.claims.gameSessionId, match.id, "ready");
  f.allocator.report(b.claims.gameSessionId, match.id, "ready");
  assert.equal(f.allocator.snapshot()[0].state, "ready");
  for (let i = 0; i < 5; i++) {
    f.advance(30000);
    for (const player of [a, b]) f.allocator.report(player.claims.gameSessionId, match.id, "ready");
    f.allocator.prune();
  }
  assert.equal(f.matches.size, 2);
  assert.throws(() => f.allocator.report(a.claims.gameSessionId, match.id, "loading"), /cannot return/);
  for (const player of [a, b]) f.allocator.report(player.claims.gameSessionId, match.id, "playing");
  assert.equal(f.allocator.snapshot()[0].state, "playing");
  assert.throws(() => f.allocator.report(a.claims.gameSessionId, match.id, "ready"), /cannot return/);
});

for (const lateWatcher of [false, true]) test(`loaded match restores its native session once, watcher ${lateWatcher ? "after" : "before"} ready`, () => {
  const f = setup(), a = f.join(); f.join();
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  const placement = f.matches.get(a.claims.gameSessionId), assignments = new Map();
  const request = Buffer.concat([Buffer.alloc(16), nativeUuid(a.claims.profileId)]);
  function ask(id) {
    const channel = { channel: id, groupSession: a.session, groupToken: a.token,
      responses: [], push(data) { this.responses.push(data); } };
    f.groupChannels.add(channel);
    const result = handleGroup(42, request, channel, f.issuedTokens, { matches: f.matches, assignments });
    if (result.response) channel.push(result.response);
    return channel;
  }
  for (const id of [1, 2]) assert.equal(ask(id).responses.length, 1);
  let watcher;
  if (!lateWatcher) {
    watcher = ask(3);
    f.allocator.report(a.claims.gameSessionId, match.id, "loading");
    assert.equal(watcher.responses.length, 0, "a loading client cannot receive a third join token");
  }
  f.allocator.report(a.claims.gameSessionId, match.id, "ready");
  watcher ??= ask(3);
  assert.deepEqual(watcher.responses, [serverPlayTokenResponse(request, request.subarray(0, 16), placement.endpoint, placement)]);
  for (const phase of ["ready", "ready", "playing", "playing"])
    f.allocator.report(a.claims.gameSessionId, match.id, phase);
  assert.equal(watcher.responses.length, 1);
  assert.equal(ask(4).responses.length, 0, "later watchers cannot replay the restoration");
  assert.equal(placement.instance, `match_${match.id}`);
});

test("loading heartbeats cannot extend the total loading deadline", () => {
  const f = setup(), a = f.join();
  f.maker.startVoting(f.lobby.id); f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id, true);
  for (let i = 0; i < 3; i++) {
    f.allocator.report(a.claims.gameSessionId, match.id, "loading");
    f.advance(40000);
  }
  assert.throws(() => f.allocator.report(a.claims.gameSessionId, match.id, "playing"), /timed out/);
  f.allocator.prune();
  assert.equal(f.matches.size, 0);
  assert.equal(f.allocator.snapshot()[0].state, "failed");
});

test("a host stop prepares every menu handoff before changing assignments", () => {
  const f = setup(), a = f.join(), b = f.join();
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  const addGroup = p => {
    p.channel.groupSession = p.session;
    p.channel.groupToken = p.token;
    p.channel.playTokenRequest = Buffer.concat([Buffer.alloc(16), require("../src/wire.cjs").nativeUuid(p.claims.profileId)]);
    f.groupChannels.add(p.channel);
  };
  addGroup(a);
  assert.throws(() => f.allocator.stop(match.id), /no group channel/);
  assert.equal(f.matches.size, 2);
  addGroup(b);
  assert.equal(f.allocator.stop(match.id).returned, 2);
  assert.equal(f.matches.size, 0);
  assert.equal(f.allocator.running.size, 0);
  for (const p of [a, b]) {
    const frame = new Reader(p.channel.responses.at(-1));
    frame.number(); assert.equal(frame.number(), 44);
    frame.bytes(16);
    assert(verifyTicket(key, frame.string(32768), "menu", "main_1963", p.token), "the menu handoff carries a real menu ticket");
  }
});
