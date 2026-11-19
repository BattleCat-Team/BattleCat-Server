"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { Playlists } = require("../src/playlists.cjs");
const { Matchmaking } = require("../src/matchmaking.cjs");
const { CATALOGS, nativeGuid } = require("../src/match-catalog.cjs");

function setup(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-playlists-"));
  t.after(() => fs.rmSync(directory, { recursive: true }));
  const file = path.join(directory, "server.ini");
  fs.writeFileSync(file, "; Keep this comment\r\n[Server]\r\nName=My server\r\n[Practice]\r\nPlayersPerWorld=4\r\n");
  return { file, store: new Playlists(file) };
}

test("host pools persist across restarts without changing other server settings", t => {
  const { file, store } = setup(t);
  const old = store.forBuild("main_1963").find(p => p.key === "tdm");
  const saved = store.save("main_1963", { ...old, name: "Arena fÃ¼r zwei", maps: ["arena"], minimumPlayers: 2, maximumPlayers: 2 });
  assert.match(fs.readFileSync(file,"utf8"), /^; Keep this comment\r\n\[Server\]\r\nName=My server\r\n/);
  assert.deepEqual(new Playlists(file).forBuild("main_1963").find(p => p.key === "tdm"), saved);
  const menu = store.menu("main_1963").find(p => p.key === "tdm");
  assert.equal(menu.items.length, 1);
  assert.equal(menu.name, "Arena fÃ¼r zwei");
  assert.notEqual(menu.label, old.label);
  assert.throws(() => store.save("main_1963", old), /changed/);
  fs.appendFileSync(file, "\r\n[Logging]\r\nLevel=debug\r\n");
  store.save("main_1963", { ...saved, enabled: false });
  assert.match(fs.readFileSync(file,"utf8"), /Level=debug/);
  assert(!store.menu("main_1963").some(p => p.key === "tdm"));
});

test("invalid combinations and malformed settings leave the file and active policy unchanged", t => {
  const { file, store } = setup(t);
  const old = store.forBuild("main_1963").find(p => p.key === "tdm"), before = fs.readFileSync(file,"utf8");
  for (const change of [{ maps: [] }, { modes: ["missing"] }, { maps: ["foundry"] }, { maximumPlayers: 3 },
    { minimumPlayers: 13 }, { name: "broken\n[Server]" }, { maps: ["arena","arena"] }]) {
    assert.throws(() => store.save("main_1963", { ...old, ...change }));
    assert.equal(fs.readFileSync(file,"utf8"), before);
    assert.deepEqual(store.forBuild("main_1963").find(p => p.key === "tdm"), old);
  }
  const s2 = store.forBuild("s02_65").find(p => p.key === "tdm");
  assert.throws(() => store.save("s02_65", { ...s2, screen: 7 }));
  fs.appendFileSync(file,"\n[Playlist season3.tdm]\nMaximumPlayers=3\n");
  assert.throws(() => new Playlists(file), /Invalid playlist/);
});

test("playlist revisions isolate new searches while existing rosters and repeat requests remain valid", t => {
  const { store } = setup(t);
  const maker = new Matchmaking({ playlists: store, limit: 16, lobbyMs: 60000 });
  const before = store.forBuild("main_1963").find(p => p.key === "tdm");
  const selection = [{ id: nativeGuid(before.id) }];
  const join = id => {
    const channel = { push() {} }, auth = { claims: { appBuildId: "main_1963", gameSessionId: id,
      profileId: id, nameOnPlatform: id }, expires: Date.now()+60000 };
    maker.join(channel, auth, selection);
    return { channel, auth };
  };
  const a = join("a"), first = maker.snapshot().lobbies[0];
  const changed = store.save("main_1963", { ...before, maximumPlayers: 2, maps: ["echelon-hq"] });
  join("b");
  const lobbies = maker.snapshot().lobbies;
  assert.equal(lobbies.length, 2);
  assert.equal(lobbies[0].id, first.id);
  assert.equal(lobbies[0].capacity, 12);
  assert.equal(lobbies[1].capacity, 2);
  assert.equal(lobbies[1].map,"echelon-hq");
  store.save("main_1963", { ...changed, enabled: false });
  assert.equal(maker.join(a.channel, a.auth, selection).toString("hex"), "040201");
  assert.throws(() => join("c"), /Unsupported playlists/);
  maker.leave(a.channel);
  assert.equal(maker.snapshot().lobbies.length, 1);
});

test("mixed pools sample compatible pairs and keep build-specific native map identities", t => {
  const { store } = setup(t);
  const tdm = store.forBuild("main_1963").find(p => p.key === "tdm");
  const custom = store.save("main_1963", { ...tdm, key: "custom-1", revision: null, modes: ["tdm","occupy"], maps: ["air-space"], maximumPlayers: 2 });
  const maker = new Matchmaking({ playlists: store, limit: 16, lobbyMs: 60000 });
  const modes = [];
  for (let i=0;i<2;i++) {
    const channel = { push() {} };
    maker.join(channel, { claims: { appBuildId: "main_1963", gameSessionId: `g${i}`, profileId: `p${i}`, nameOnPlatform:"P" }, expires:Date.now()+60000 }, [{ id:nativeGuid(custom.id) }]);
    const lobby = maker.snapshot().lobbies[0];
    assert.deepEqual(new Set(lobby.candidates.map(c => c.mode)), new Set(["tdm", "occupy"]));
    modes.push(lobby.mode);
    maker.leave(channel);
  }
  assert(modes.every(mode => ["tdm", "occupy"].includes(mode)));
  for (const catalog of CATALOGS)
    assert(store.menu(catalog.build).flatMap(p => p.items).every(item => catalog.maps.some(m => m.id === item.map && m.name === item.name)));
});

test("playlists offer only playable pairs and presets without any start disabled", t => {
  const { store } = setup(t);
  const s3 = store.forBuild("main_1963");
  for (const key of ["tdm", "domination", "occupy", "escort", "zone-control", "hot-shot", "team-elimination"]) {
    const playlist = s3.find(p => p.key === key);
    assert(playlist.enabled && playlist.playable && playlist.maximumPlayers === 12, key);
  }
  for (const key of ["capture-the-flag", "bomb", "tilt", "defuse"]) assert(!s3.find(p => p.key === key).enabled, key);
  const moshpit = store.menu("main_1963").find(p => p.key === "arena-moshpit");
  const catalog = CATALOGS.find(c => c.build === "main_1963");
  assert(moshpit.items.every(item => !["capture-the-flag"].includes(catalog.modes.find(m => m.id === item.mode).key)));
});

test("Season 3 PvE searches keep six human slots and cannot enter a host's PvP lobby", t => {
  const { store } = setup(t);
  assert(!store.forBuild("s02_65").some(p => p.screen === 6 || p.screen === 7));
  const preset = store.forBuild("main_1963").find(p => p.key === "vs-bots-arena");
  assert.equal(preset.maximumPlayers,6);
  assert.throws(() => store.save("main_1963", { ...preset,maximumPlayers:12 }),/Invalid playlist/);
  const maker = new Matchmaking({ playlists:store,limit:16,lobbyMs:60000 });
  maker.create("main_1963","domination","arena",12);
  const channel={ push() {} };
  maker.join(channel,{ claims:{ appBuildId:"main_1963",gameSessionId:"pve",profileId:"pve",nameOnPlatform:"Player" },
    expires:Date.now()+60000 },[{ id:nativeGuid(preset.id) }]);
  const waiting=maker.snapshot().lobbies;
  assert.equal(waiting.length,2);
  assert.equal(waiting[1].capacity,6);
  assert.equal(waiting[0].players.length,0);
  assert.throws(() => maker.edit(waiting[1].id,"domination","arena",12),/six human/);
  maker.leave(channel);
  assert.equal(maker.snapshot().lobbies.length,1);
});
