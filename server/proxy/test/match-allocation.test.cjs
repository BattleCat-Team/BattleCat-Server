"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { randomUUID } = require("node:crypto");
const { Matchmaking } = require("../src/matchmaking.cjs");
const { MatchAllocations } = require("../src/match-allocation.cjs");
const { Playlists } = require("../src/playlists.cjs");
const { CATALOGS, nativeGuid } = require("../src/match-catalog.cjs");
const { issueTicket, verifyTicket } = require("../src/tickets.cjs");
const { Reader, lease, nativeUuid, string, varint } = require("../src/wire.cjs");
const { handleMatch } = require("../src/services/match.cjs");
const { placeTeams } = require("../src/team-placement.cjs");
const { handleGroup, serverPlayTokenResponse, playerHandoff } = require("../src/services/group.cjs");
const key = Buffer.alloc(32, 0x23);

function setup(build = "main_1963") {
  let now = Date.now();
  const clock = () => now, matches = new Map(), issuedTokens = new Map();
  const parties = new Map(), groupChannels = new Set();
  const maker = new Matchmaking({ playlists: new Playlists(require("node:path").resolve(__dirname, "../../server.ini")),
    limit: 8, lobbyMs: 120000, playerWaitMs: 0, clock, choose: () => 0,
    readParty: id => parties.get(id) ?? [...parties.values()].find(party => party.groupId === id),
    playerParty: profile => [...parties.values()].find(party => party.members.includes(profile)),
    findFollower: (profile, build) => playerHandoff(groupChannels, profile, build) });
  const allocator = new MatchAllocations({ matchmaking: maker, matches, issuedTokens, key, groupChannels,
    gameServer: { address: "192.0.2.17", port: build === "main_1963" ? 20003 : 20002, connectionType: 1 }, clock });
  const lobby = maker.create(build, "tdm", "arena", 12);
  function player() {
    const token = randomUUID().replaceAll("-", "");
    const claims = { sid: randomUUID(), gameSessionId: randomUUID(), profileId: randomUUID(), appBuildId: build,
      nameOnPlatform: `Player ${issuedTokens.size + 1}` };
    claims.userId = claims.profileId;
    const session = { claims, expires: now + 120000 };
    issuedTokens.set(token, session);
    const channel = { responses: [], push(data) { this.responses.push(data); } };
    return { token, claims, session, channel };
  }
  const list = CATALOGS.find(c => c.build === build).modes.find(m => m.key === "tdm");
  const playlists = [{ id: nativeGuid(list.playlist) }];
  function join() {
    const p = player();
    maker.join(p.channel, p.session, playlists, p.token);
    return p;
  }
  function openGroup(p) {
    const channel = { groupSession: p.session, groupToken: p.token,
      playTokenRequest: Buffer.concat([nativeUuid(randomUUID()), nativeUuid(p.claims.profileId)]),
      push(data) { p.channel.responses.push(data); } };
    groupChannels.add(channel);
    return channel;
  }
  function party(...players) {
    for (const p of players.slice(1)) p.group = openGroup(p);
    const group = { id: randomUUID(), groupId: randomUUID(), revision: "1",
      leader: players[0].claims.profileId, members: players.map(p => p.claims.profileId) };
    parties.set(group.id, group);
    return group;
  }
  function queue(p, groupId, roster = [p]) {
    const zero = Buffer.alloc(16);
    const request = Buffer.concat([lease(p.token, 60), lease("", 0), varint(roster.length),
      ...roster.map(p => Buffer.concat([varint(2), string(p.claims.userId), string(p.claims.nameOnPlatform),
        Buffer.alloc(5), lease(issueTicket(key, "mm", build, p.token), 60), varint(0)])),
      varint(1), playlists[0].id, string("TDM"), Buffer.alloc(3),
      groupId ? nativeUuid(groupId) : zero, zero, string(""), zero, Buffer.alloc(6),
      ...(build === "main_1963" ? [zero, zero, Buffer.alloc(2)] : []), varint(0)]);
    return handleMatch(0, request, p.channel, issuedTokens, { key, matches, matchmaking: maker });
  }
  return { maker, allocator, matches, issuedTokens, groupChannels, lobby, join, player, group: openGroup, party, queue,
    advance(ms) { now += ms; } };
}

for (const build of ["s02_65", "main_1963"]) test(`${build}: a party reserves seats together and gets private same-team assignments`, () => {
  const f = setup(build), a = f.player(), b = f.player(), other = f.player(), party = f.party(a, b);
  assert.equal(f.queue(other, party.id).event, "match-request-rejected");
  assert.equal(f.queue(b).event, "match-request-rejected", "only the leader searches");
  assert.equal(f.maker.members.size, 0);
  const opponent = f.join();
  assert.equal(f.queue(a, undefined, [a, other]).event, "match-request-rejected", "only party members may be listed");
  // The native leader lists the whole party without a group ID.
  assert.equal(f.queue(a, undefined, [a, b]).event, "match-queued");
  assert.equal(f.maker.members.size, 3);
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  const placed = p => match.players.find(player => player.profile === p.claims.profileId);
  assert.equal(placed(a).team, placed(b).team);
  assert.notEqual(placed(a).team, placed(opponent).team);
  assert.notEqual(placed(a).slot, placed(b).slot);
  const first = f.matches.get(a.claims.gameSessionId), second = f.matches.get(b.claims.gameSessionId);
  for (const player of [a, b, opponent]) {
    const sizes = f.matches.get(player.claims.gameSessionId).match.rosterTeamSizes;
    assert.equal(sizes[placed(a).team], 2);
    assert.equal(sizes[placed(opponent).team], 1);
  }
  assert.notEqual(first.ticket, second.ticket);
  assert(verifyTicket(key, first.ticket, `match-${match.id}`, build, a.token));
  assert(!verifyTicket(key, second.ticket, `match-${match.id}`, build, a.token));
  const assignment = new Reader(a.channel.responses.at(-1));
  assignment.number();
  assert.equal(assignment.number(), 3);
  for (let i = 0; i < 2; i++) {
    assert.equal(assignment.string(1023), first.ticket);
    for (let j = 0; j < 3; j++) assignment.number();
  }
  const grant = assignment.string(1023);
  assert(grant && grant !== first.ticket);
  assert.equal(assignment.number(), 120);
  assert.equal(assignment.number(), 0);
  assert.equal(assignment.number(), 0);
  assert.deepEqual(assignment.rest(), first.gameInfo);
  const confirm = (player, partyId, value) => handleGroup(43,
    Buffer.concat([nativeUuid(partyId), varint(1), lease(value, 120)]),
    { groupSession: player.session, groupToken: player.token }, f.issuedTokens, { matches: f.matches });
  assert.equal(confirm(b, party.id, grant).event, "group-party-handoff-rejected");
  assert.equal(confirm(a, party.groupId, grant).event, "group-party-handoff-rejected");
  assert.equal(confirm(a, party.id, first.ticket).event, "group-party-handoff-rejected");
  assert.equal(b.channel.responses.length, 0);
  const response = confirm(a, party.id, grant);
  assert.equal(response.event, "group-party-handoff-replied");
  assert.deepEqual(response.response, serverPlayTokenResponse(
    Buffer.concat([nativeUuid(party.id), nativeUuid(a.claims.profileId)]), nativeUuid(party.id), first.endpoint, first));
  const handoff = new Reader(b.channel.responses.at(-1));
  handoff.number();
  assert.equal(handoff.number(), 44, "the follower is moved by a group play token");
  assert(b.channel.responses.at(-1).includes(nativeUuid(party.id)), "the token names the follower's party");
  assert.equal(handoff.bytes(16).toString("hex"), nativeUuid(party.id).toString("hex"));
  assert.equal(handoff.string(1023), second.ticket);
  confirm(a, party.id, grant);
  assert.equal(b.channel.responses.length, 1, "a repeated confirmation does not move the follower again");
  for (const player of [a, b]) {
    const channel = { channel: 9, groupSession: player.session, groupToken: player.token };
    const request = Buffer.concat([Buffer.alloc(16), nativeUuid(player.claims.profileId)]);
    const reopened = handleGroup(42, request, channel, f.issuedTokens, { matches: f.matches });
    const token = new Reader(reopened.response);
    token.number();
    assert.equal(token.number(), 44);
    assert.deepEqual(token.bytes(16), nativeUuid(party.id), "the reopened channel receives the shared party ID");
    assert.equal(token.string(1023), f.matches.get(player.claims.gameSessionId).ticket);
  }
  party.revision = "2";
  f.maker.prune();
  assert.equal(f.matches.size, 3, "a revised party cannot alter a committed match");
});

test("a cancelled search, new roster revision or lost follower releases the whole party", () => {
  const f = setup(), a = f.player(), b = f.player(), party = f.party(a, b);
  f.queue(a);
  assert.equal(f.maker.members.size, 2);
  f.maker.leave(a.channel);
  assert.equal(f.maker.members.size, 0);
  f.queue(a);
  party.revision = "2";
  f.maker.prune();
  assert.equal(f.maker.members.size, 0);
  assert.equal(f.matches.size, 0);
  f.queue(a);
  f.groupChannels.delete(b.group);
  f.maker.prune();
  assert.equal(f.maker.members.size, 0);
  assert.equal(f.queue(a).event, "match-request-rejected");
});

test("a party without opponents keeps waiting when bots are disabled", () => {
  const f = setup(), a = f.player(), b = f.player();
  f.party(a, b);
  f.queue(a);
  f.maker.finishVoting(f.lobby.id);
  assert.throws(() => f.allocator.start(f.lobby.id), /opposing player/);
  const opponent = f.join();
  const match = f.allocator.start(f.lobby.id);
  assert.notEqual(match.players[0].team, match.players.find(p => p.profile === opponent.claims.profileId).team);
});

test("a partition must fit every party within one team and break ties in queue order", () => {
  const members = ["a", "a", "a", "b", "b", "b", "c", "c"].map(partyId => ({ partyId }));
  assert.equal(placeTeams(members, 8), null);
  assert.deepEqual(placeTeams(members, 10).map(p => p.team), [0, 0, 0, 1, 1, 1, 0, 0]);
  const f = setup(), players = Array.from({ length: 8 }, f.player);
  for (const group of [players.slice(0, 3), players.slice(3, 6), players.slice(6)]) {
    f.party(...group);
    assert.equal(f.queue(group[0]).event, "match-queued");
  }
  assert.equal(f.lobby.members.size, 8);
  assert.throws(() => f.maker.edit(f.lobby.id, "tdm", "arena", 8), /splitting a party/);
});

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

test("automatic handoff shows the vote's winner for 3 seconds and holds unsupported maps", () => {
  const f = setup(); f.join(); f.join();
  f.maker.finishVoting(f.lobby.id);
  f.allocator.tick();
  f.advance(2999); f.allocator.tick(); assert.equal(f.matches.size, 0);
  f.advance(1); f.allocator.tick(); assert.equal(f.matches.size, 2);

  const g = setup(); g.join(); g.join();
  g.maker.edit(g.lobby.id, "capture-the-flag", "arena", 12);
  assert.match(g.allocator.reason(g.lobby), /not been reconstructed/);
  g.advance(35000); g.allocator.tick(); assert.equal(g.matches.size, 0);
});

test("a late joiner leaves the menu before the match arrives, and followers do not search again", (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const f = setup(), a = f.join();
  f.maker.departure = { settleMs: 3500, timeoutMs: 5000 };
  f.maker.startVoting(f.lobby.id);
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id, true);
  f.allocator.report(a.claims.gameSessionId, match.id, "playing");
  const b = f.player(), c = f.player(), told = [];
  f.party(b, c);
  const leave = f.maker.watch(b.claims.gameSessionId, update => told.push(update));
  const answer = f.queue(b, undefined, [b, c]);
  assert.equal(answer.event, "match-queued");
  assert.deepEqual(told.at(-1), { depart: true });
  assert.ok(answer.response.length < 16, "only the player count");
  assert.equal(b.channel.responses.length, 0);
  leave();
  t.mock.timers.tick(3499);
  assert.equal(b.channel.responses.length, 0);
  t.mock.timers.tick(1);
  assert.equal(b.channel.responses.length, 1);
  assert.equal(f.matches.get(b.claims.gameSessionId).match.searched, undefined);
  assert.equal(f.matches.get(c.claims.gameSessionId).match.searched, false);
});

test("late joining fills open bot slots on the smaller team, supports parties, and refuses near-end matches", () => {
  const f = setup();
  const a = f.join();
  f.maker.startVoting(f.lobby.id);
  f.maker.finishVoting(f.lobby.id);
  // Start 12-slot match with 1 human on Alpha (11 open bot slots).
  const match = f.allocator.start(f.lobby.id, true);
  f.allocator.report(a.claims.gameSessionId, match.id, "ready");
  f.allocator.report(a.claims.gameSessionId, match.id, "playing");

  // Solo player queues -> immediately late-joins Bravo (team 1, slot 0).
  const b = f.player();
  const resB = f.queue(b);
  assert.equal(resB.event, "match-queued");
  assert.equal(f.maker.lobbies.size, 0, "did not create a new waiting lobby");
  const handoffB = f.matches.get(b.claims.gameSessionId);
  assert.ok(handoffB, "late joiner received a match assignment");
  assert.equal(handoffB.match.id, match.id);
  assert.equal(handoffB.match.team, 1);
  assert.equal(handoffB.match.slot, 0);

  // Party of 2 queues -> both join the same team atomically with a party handoff.
  const c = f.player(), d = f.player();
  const party = f.party(c, d);
  const resCD = f.queue(c, undefined, [c, d]);
  assert.equal(resCD.event, "match-queued");
  const handoffC = f.matches.get(c.claims.gameSessionId);
  const handoffD = f.matches.get(d.claims.gameSessionId);
  assert.equal(handoffC.match.id, match.id);
  assert.equal(handoffD.match.id, match.id);
  assert.equal(handoffC.match.team, handoffD.match.team);
  assert.notEqual(handoffC.match.slot, handoffD.match.slot);
  assert.ok(handoffC.partyHandoff);

  // When gameserver marks the match near the end (not joinable), new searches open a waiting lobby instead.
  f.allocator.reportJoinable(match.id, false);
  assert.equal(f.allocator.snapshot()[0].joinable, false);
  const late = f.player();
  assert.equal(f.queue(late).event, "match-queued");
  assert.equal(f.matches.has(late.claims.gameSessionId), false);
  assert.equal(f.maker.lobbies.size, 1);

  // Also test the proxy's time-based fallback near end of a 10-min TDM match.
  f.allocator.reportJoinable(match.id, true);
  assert.equal(f.allocator.canLateJoin(f.allocator.running.get(match.id)), true);
  f.advance(450000); // 7m30s elapsed -> last 25% of 10-min TDM
  assert.equal(f.allocator.canLateJoin(f.allocator.running.get(match.id)), false);
});

for (const [mode, map] of [["escort", "jorvik"], ["occupy", "air-space"], ["hot-shot", "arena"]]) {
  test(`${mode} is playable on ${map}`, () => {
    const f = setup();
    f.join();
    f.join();
    f.maker.edit(f.lobby.id, mode, map, 12);
    f.lobby.ballot.pin(f.lobby.ballot.choices[0]);
    const catalog = f.maker.snapshot().catalogs.find(c => c.build === "main_1963");
    assert(catalog.maps.find(entry => entry.key === map).playable.includes(mode));
    const match = f.allocator.start(f.lobby.id);
    assert.equal(match.mode, mode);
    assert.equal(match.map, map);
  });
}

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

test("re-joining a running match after leaving replaces the stale left entry instead of failing report()", () => {
  const f = setup(), a = f.join(), b = f.join();
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  f.allocator.report(a.claims.gameSessionId, match.id, "playing");
  f.allocator.report(b.claims.gameSessionId, match.id, "playing");
  f.allocator.reportJoinable(match.id, true);
  f.allocator.report(a.claims.gameSessionId, match.id, "left");

  // Same player (same gameSessionId) searches again and late-joins the same running match.
  const rejoinChannel = { responses: [], push(data) { this.responses.push(data); } };
  const tdm = CATALOGS.find(c => c.build === "main_1963").modes.find(m => m.key === "tdm");
  const reply = f.maker.join(rejoinChannel, a.session, [{ id: nativeGuid(tdm.playlist) }], a.token);
  assert.ok(reply);
  assert.doesNotThrow(() => f.allocator.report(a.claims.gameSessionId, match.id, "ready"));
  assert.doesNotThrow(() => f.allocator.report(a.claims.gameSessionId, match.id, "playing"));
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

test("return with party prepares only the current party's handoffs atomically", () => {
  const f = setup(), a = f.player(), b = f.player(), opponent = f.join();
  const party = f.party(a, b);
  f.queue(a);
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id);
  f.groupChannels.delete(b.group);
  assert.throws(() => f.allocator.returnParty(b.claims.gameSessionId), /party leader/);
  f.group(a);
  assert.throws(() => f.allocator.returnParty(a.claims.gameSessionId), /no group channel/);
  assert.equal(f.matches.size, 3);
  f.group(b);
  assert.deepEqual(f.allocator.returnParty(a.claims.gameSessionId), { id: match.id, returned: 2 });
  assert.deepEqual([...f.matches.keys()], [opponent.claims.gameSessionId]);
  assert.equal(f.allocator.running.size, 1);
  for (const player of [a, b]) {
    const channel = { channel: 10, groupSession: player.session, groupToken: player.token };
    const request = Buffer.concat([Buffer.alloc(16), nativeUuid(player.claims.profileId)]);
    const options = { matches: f.matches, playerParty: f.maker.playerParty };
    const menu = handleGroup(42, request, channel, f.issuedTokens, options).response;
    for (const response of [player.channel.responses.at(-1), menu]) {
      const frame = new Reader(response);
      frame.number();
      assert.equal(frame.number(), 44);
      assert.deepEqual(frame.bytes(16), nativeUuid(party.id));
    }
    const newLogin = { expires: player.session.expires, claims: { ...player.claims, gameSessionId: randomUUID() } };
    const freshChannel = { channel: 6, groupSession: newLogin, groupToken: "fresh-login" };
    const freshMenu = new Reader(handleGroup(42, request, freshChannel, f.issuedTokens, options).response);
    freshMenu.number();
    assert.equal(freshMenu.number(), 44);
    assert.deepEqual(freshMenu.bytes(16), Buffer.alloc(16));
  }
});

test("equal teams get the closest skill rating, with parties together", () => {
  const strength = (members, placements) => placements.reduce((sums, { team }, index) => (sums[team] += members[index].rating, sums), [0, 0]);
  const solos = [350, 340, 150, 120, 210, 230].map(rating => ({ rating }));
  const placed = placeTeams(solos, 12);
  assert.deepEqual(strength(solos, placed), [700, 700]);
  assert.equal(placed.filter(p => p.team === 0).length, 3);
  assert.deepEqual(placed.filter(p => p.team === 1).map(p => p.slot), [0, 1, 2]);
  const party = [{ rating: 300, partyId: "a" }, { rating: 300, partyId: "a" }, { rating: 100 }, { rating: 350 }, { rating: 120 }, { rating: 110 }];
  const teams = placeTeams(party, 12).map(p => p.team);
  assert.equal(teams[0], teams[1]);
  assert.deepEqual(teams, [0, 0, 0, 1, 1, 1], "a lead is worth less than equal teams");
  const large = placeTeams([...Array.from({ length: 18 }, (_, i) => ({ rating: 100 + i })), ...Array.from({ length: 6 }, () => ({ partyId: "six", rating: 100 }))], 24);
  assert.deepEqual(large.map(p => p.team).sort().join(""), "0".repeat(12) + "1".repeat(12));
  assert.equal(new Set(large.slice(18).map(p => p.team)).size, 1);
  assert.equal(new Set(large.map(p => `${p.team}/${p.slot}`)).size, 24);
  assert.equal(large[0].team, 0);
  assert.deepEqual(placeTeams(Array.from({ length: 5 }, () => ({ rating: 150 })), 12).map(p => p.team), [0, 1, 0, 1, 0]);
});

test("a player can return to the match they just left", () => {
  const f = setup(), a = f.join(), b = f.join();
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id, true);
  for (const p of [a, b]) for (const phase of ["ready", "playing"]) f.allocator.report(p.claims.gameSessionId, match.id, phase);
  f.allocator.report(b.claims.gameSessionId, match.id, "left");
  f.queue(b);
  assert.equal(f.matches.get(b.claims.gameSessionId).match.id, match.id);
  for (const phase of ["loading", "ready", "playing"]) f.allocator.report(b.claims.gameSessionId, match.id, phase);
  assert.equal(f.allocator.running.get(match.id).players.length, 2, "their old place is gone");
});

test("a late joiner goes to the weaker of two equal teams", () => {
  const f = setup();
  const ratings = new Map();
  f.maker.rating = profile => ratings.get(profile) ?? 150;
  const players = [350, 150].map(rating => {
    const p = f.player();
    ratings.set(p.claims.profileId, rating);
    f.queue(p);
    return p;
  });
  f.maker.finishVoting(f.lobby.id);
  const match = f.allocator.start(f.lobby.id, true);
  const assigned = p => f.matches.get(p.claims.gameSessionId).match;
  assert.deepEqual(players.map(p => assigned(p).rating), [350, 150]);
  for (const p of players) for (const phase of ["ready", "playing"]) f.allocator.report(p.claims.gameSessionId, match.id, phase);
  const late = f.player();
  f.queue(late);
  assert.equal(assigned(late).id, match.id);
  assert.equal(assigned(late).team, assigned(players[1]).team);
});

test("hybrid mode prioritizes filling Dedicated lobbies/matches with P2P players while keeping Dedicated players out of P2P", () => {
  const f = setup();
  const fakeHost = { profile: "host-peer" };
  const fakeHosts = {
    chosen: lobby => lobby.p2p ? { host: fakeHost } : null,
    endpoint: () => ({ address: "127.0.0.1", port: 29999, connectionType: 1 }),
    endpointIn: () => ({ address: "127.0.0.1", port: 29999, connectionType: 1 }),
    begin() {},
    canJoin: () => true,
    join() {},
    tick() {},
  };
  f.maker.isP2p = claims => Boolean(claims.p2p);
  f.allocator.hosts = fakeHosts;
  f.allocator.hosting = { dedicated: true, p2p: true };

  f.maker.lobbies.clear();
  // P2P player searching alone creates a P2P lobby; Dedicated player MUST NOT join it.
  const p2p1 = f.player();
  p2p1.claims.p2p = true;
  f.queue(p2p1);
  const ded1 = f.player();
  f.queue(ded1);
  assert.equal(f.maker.lobbies.size, 2);
  const lobbies = [...f.maker.lobbies.values()];
  const p2pLobby = lobbies.find(l => l.p2p);
  const dedLobby = lobbies.find(l => !l.p2p);
  assert.ok(dedLobby && p2pLobby);

  // Another Dedicated player joins the Dedicated lobby (now 2 players > 1 in P2P lobby).
  const ded2 = f.player();
  f.queue(ded2);
  assert.equal(dedLobby.members.size, 2);

  // A P2P player searching now joins the fuller Dedicated lobby instead of splitting further.
  const p2pFill = f.player();
  p2pFill.claims.p2p = true;
  f.queue(p2pFill);
  assert.equal(dedLobby.members.size, 3);

  // Start the Dedicated match; a searching P2P player late-joins it to fill the match!
  f.maker.finishVoting(dedLobby.id);
  const dedMatch = f.allocator.start(dedLobby.id);
  assert.equal(f.allocator.running.get(dedMatch.id).p2p, false);
  for (const p of [ded1, ded2, p2pFill]) {
    for (const phase of ["ready", "playing"]) f.allocator.report(p.claims.gameSessionId, dedMatch.id, phase);
  }

  const p2pLate = f.player();
  p2pLate.claims.p2p = true;
  f.queue(p2pLate);
  assert.equal(f.matches.has(p2pLate.claims.gameSessionId), true, "P2P player should late-join open Dedicated match");
  assert.equal(f.matches.get(p2pLate.claims.gameSessionId).match.id, dedMatch.id);

  // A P2P lobby with NO host ready still fails cleanly instead of silently ignoring P2P state.
  f.maker.startVoting(p2pLobby.id);
  f.maker.finishVoting(p2pLobby.id);
  fakeHosts.chosen = () => null;
  assert.throws(() => f.allocator.start(p2pLobby.id, true), /No match host is ready/);
});
