"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { Ballot, candidates } = require("../src/ballot.cjs");
const { Matchmaking } = require("../src/matchmaking.cjs");
const { Playlists } = require("../src/playlists.cjs");
const { CATALOGS, nativeGuid, playableModes } = require("../src/match-catalog.cjs");
const store = new Playlists(require("node:path").resolve(__dirname, "../../server.ini"));

test("random nomination prefers distinct maps and preserves published playlist indices", () => {
  const pool = [{ map: "arena", itemIndex: 7 }, { map: "arena", itemIndex: 8 }, { map: "showtime", itemIndex: 20 }];
  assert.deepEqual(candidates(pool, () => 0), [pool[0], pool[2]]);
  assert.deepEqual(candidates(pool, n => n-1), [pool[2], pool[1]]);
  assert.deepEqual(candidates([pool[0]], () => 0), [pool[0]]);
});

test("a mode with a single map is nominated as often as the others", () => {
  const pool = [..."abcdef"].map((map, itemIndex) => ({ map, mode: "tdm", itemIndex }));
  pool.push({ map: "forest", mode: "lum-hunt", itemIndex: 6 });
  assert.equal(candidates(pool, n => n-1)[0].mode, "lum-hunt");
  const calls = [];
  candidates(pool, n => { calls.push(n); return 0; });
  assert.deepEqual(calls.slice(0, 2), [2, 6], "one of two modes, then one of its six maps");
});

test("the native random option resolves to an unlisted eligible pair and rejects forged or repeated votes", () => {
  const pool = [0,1,2,3].map(i => ({ map: `map-${i}`, mode: "tdm", mapId: `m${i}`, modeId: "mode", itemIndex: i }));
  const choices = [...pool.slice(0,2), { random: true, mapId: "random", modeId: "null", itemIndex: -1 }];
  const ballot = new Ballot(choices, pool, n => n-1);
  assert.throws(() => ballot.vote("p", "m0", "mode", 0), /closed/);
  ballot.start(1000, 25000);
  assert.throws(() => ballot.start(1000,25000), /already/);
  for (const vote of [["m0", "mode", 1], ["m3", "mode", 3], ["random", "mode", -1]])
    assert.throws(() => ballot.vote("p", ...vote), /choice/);
  ballot.vote("p", "random", "null", -1);
  ballot.vote("p", "random", "null", -1);
  assert.throws(() => ballot.vote("p", "m0", "mode", 0), /already voted/);
  assert.deepEqual(ballot.tally(), [0,0,1]);
  assert.equal(ballot.snapshot(21000).remainingMs, 5000);
  assert.throws(() => ballot.finish(3), /Unknown/);
  assert.equal(ballot.state, "voting");
  assert.equal(ballot.finish(), pool[3]);
  assert.equal(ballot.winner, 2);
  assert.throws(() => ballot.vote("q", "m0", "mode", 0), /closed/);
});

// A ballot needs at least three playable TDM maps (Season 2 has one).
const voting = CATALOGS.filter(c => c.maps.filter(map => playableModes(c, map).includes("tdm")).length >= 3);
for (const catalog of voting) test(`${catalog.name} publishes session-bound ballots, removes departed votes and freezes the winner`, () => {
  let now = 1000;
  const maker = new Matchmaking({ playlists: store, limit: 16, lobbyMs: 60000, playerWaitMs: 0, votingMs: 5000, clock: () => now, choose: () => 0 });
  const playlist = store.forBuild(catalog.build).find(p => p.key === "tdm");
  const updates = [];
  const close = maker.watch("game-a", update => updates.push(update));
  assert.equal(updates[0], null);
  function join(id) {
    const channel = { push() {} };
    maker.join(channel, { claims: { appBuildId: catalog.build, profileId: id, gameSessionId: `game-${id}`, nameOnPlatform: id },
      expires: 50000 }, [{ id: nativeGuid(playlist.id) }]);
    return channel;
  }
  const a = join("a");
  assert.equal(updates.at(-1).state, "waiting");
  const b = join("b"), lobby = maker.snapshot().lobbies[0];
  assert.equal(updates.at(-1).state, "voting");
  assert.equal(lobby.candidates.length, 3);
  const choice = lobby.candidates[1];
  assert.throws(() => maker.vote("foreign", choice.mapId, choice.modeId, choice.itemIndex), /not queued/);
  assert.throws(() => maker.vote("game-a", choice.mapId, choice.modeId, 255), /choice/);
  maker.vote("game-a", choice.mapId, choice.modeId, choice.itemIndex);
  maker.vote("game-b", choice.mapId, choice.modeId, choice.itemIndex);
  assert.equal(updates.at(-1).candidates[1].votes, 2);
  maker.leave(b);
  assert.equal(updates.at(-1).candidates[1].votes, 1);
  now += 5000;
  const selected = maker.snapshot().lobbies[0];
  assert.equal(selected.state, "ready");
  assert.equal(selected.map, choice.map);
  assert.equal(selected.winner, 1);
  assert.throws(() => maker.vote("game-a", choice.mapId, choice.modeId, choice.itemIndex), /closed/);
  join("c");
  assert.equal(maker.snapshot().lobbies[0].map, choice.map);
  maker.leave(a);
  assert.equal(updates.at(-1), null);
  close();
  assert.equal(maker.watchers.size, 0);
});

test("the host can start with one player and select a candidate, without allocating a game server", () => {
  const maker = new Matchmaking({ playlists: store, limit: 16, lobbyMs: 60000, playerWaitMs: 0, choose: () => 0 });
  const playlist = store.forBuild("main_1963").find(p => p.key === "tdm");
  const lobby = maker.create("main_1963", "tdm", "arena", 4);
  assert.throws(() => maker.startVoting(lobby.id), /At least one/);
  const channel = { push() {} };
  maker.join(channel, { claims: { appBuildId: "main_1963", profileId: "p", gameSessionId: "g", nameOnPlatform: "P" },
    expires: Date.now()+60000 }, [{ id: nativeGuid(playlist.id) }]);
  assert.equal(maker.startVoting(lobby.id).state, "voting");
  assert.throws(() => maker.finishVoting(lobby.id, -1), /Unknown/);
  const selected = maker.finishVoting(lobby.id, 0);
  assert.equal(selected.map, "arena");
  assert.equal(selected.state, "ready");
  assert.equal(selected.players.length, 1);
  maker.leave(channel);
  assert.equal(maker.snapshot().lobbies[0].state, "waiting");
});


test("host overrides publish the frozen playlist, preserve the ballot layout and synchronize capacity independently", () => {
  const maker = new Matchmaking({ playlists: store, limit: 16, lobbyMs: 60000, playerWaitMs: 0, choose: () => 0 });
  const playlist = store.forBuild("main_1963").find(p => p.key === "arena-moshpit");
  const updates = [];
  maker.watch("g", value => updates.push(value));
  maker.join({ push() {} }, { claims: { appBuildId: "main_1963", profileId: "p", gameSessionId: "g", nameOnPlatform: "P" },
    expires: Date.now()+60000 }, [{ id: nativeGuid(playlist.id) }]);
  let lobby = maker.snapshot().lobbies[0];
  maker.startVoting(lobby.id);
  const choice = lobby.candidates[0];
  maker.vote("g", choice.mapId, choice.modeId, choice.itemIndex);
  maker.edit(lobby.id, lobby.mode, lobby.map, 4);
  assert.equal(updates.at(-1).playlist.maximumPlayers, 4);
  assert.equal(updates.at(-1).state, "voting");
  assert.equal(updates.at(-1).candidates[0].votes, 1);
  const pool = maker.pool("main_1963", playlist.maps, playlist.modes);
  const replacement = pool.find(p => p.mode !== lobby.mode && p.map === lobby.map);
  maker.edit(lobby.id, replacement.mode, replacement.map, 4);
  const snapshot = updates.at(-1);
  assert.equal(snapshot.state, "ready");
  assert.equal(snapshot.candidates.length, 3, "the native voting widget retains all of its slots");
  assert.deepEqual(snapshot.selected, { map: replacement.mapId, mode: replacement.modeId, variant: 0 });
  assert.equal(snapshot.candidates[snapshot.winner].modeId, replacement.modeId);
  assert.equal(snapshot.candidates.reduce((n,c)=>n+c.votes,0),0, "a host override does not attribute player votes to a different map");
  assert.equal(store.forBuild("main_1963").find(p=>p.id===playlist.id).maximumPlayers,12,"other lobbies retain host playlist policy");
});


test("an operator can force a different compatible mode without changing other queues or old item indices", () => {
  const maker = new Matchmaking({ playlists: store, limit: 16, lobbyMs: 60000, playerWaitMs: 0, choose: () => 0 });
  const playlist = store.forBuild("main_1963").find(p => p.key === "tdm");
  const updates = [];
  maker.watch("g", value => updates.push(value));
  maker.join({ push() {} }, { claims: { appBuildId: "main_1963", profileId: "p", gameSessionId: "g", nameOnPlatform: "P" },
    expires: Date.now()+60000 }, [{ id: nativeGuid(playlist.id) }]);
  const before = updates.at(-1), lobby = maker.snapshot().lobbies[0];
  maker.edit(lobby.id, "occupy", "echelon-hq", 4);
  const after = updates.at(-1);
  assert.deepEqual(after.playlist.items.slice(0,-1), before.playlist.items);
  assert.equal(after.playlist.items.length, before.playlist.items.length+1);
  assert.equal(after.candidates[after.winner].itemIndex, before.playlist.items.length);
  assert.deepEqual(after.selected, { map:after.playlist.items.at(-1).map, mode:after.playlist.items.at(-1).mode, variant:0 });
  assert.equal(after.playlist.maximumPlayers,4);
  assert.equal(maker.snapshot().lobbies[0].mode,"occupy");
  assert.equal(store.forBuild("main_1963").find(p=>p.id===playlist.id).modes.length,1);
});
