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

test("a playlist can hold twelve players a team and no more", t => {
  const { store } = setup(t);
  const tdm = store.forBuild("main_1963").find(p => p.key === "tdm");
  const saved = store.save("main_1963", { ...tdm, maximumPlayers: 24 });
  assert.equal(saved.maximumPlayers, 24);
  assert.throws(() => store.save("main_1963", { ...saved, maximumPlayers: 26 }), /Invalid playlist/);
});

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
  const maker = new Matchmaking({ playlists: store, limit: 16, lobbyMs: 60000, playerWaitMs: 0 });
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
  const maker = new Matchmaking({ playlists: store, limit: 16, lobbyMs: 60000, playerWaitMs: 0 });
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
  for (const key of ["tdm", "domination", "occupy", "escort", "zone-control", "hot-shot", "bomb"]) {
    const playlist = s3.find(p => p.key === key);
    assert(playlist.enabled && playlist.playable && playlist.maximumPlayers === 12, key);
  }
  for (const key of ["capture-the-flag", "tilt", "team-elimination"]) assert(!s3.find(p => p.key === key).enabled, key);
  const party = s3.find(p => p.key === "party-modes");
  assert(party.enabled && party.playable && !s3.some(p => p.key === "new-bomb"));
  const listed = store.menu("main_1963").find(p => p.key === "party-modes").items;
  assert.deepEqual([...new Set(listed.map(item => item.variant))].sort((a, b) => a - b), [8, 10, 11, 12, 13, 15, 16, 26]);
  const moshpit = store.menu("main_1963").find(p => p.key === "arena-moshpit");
  const catalog = CATALOGS.find(c => c.build === "main_1963");
  assert(moshpit.items.every(item => !["capture-the-flag"].includes(catalog.modes.find(m => m.id === item.mode).key)));
  // The catalog's disabled maps and modes leave every menu, ballot pool and lobby editor.
  const lab = catalog.maps.find(m => m.key === "carlyle-s-lab");
  assert(store.menu("main_1963").every(p => p.items.every(item => item.map !== lab.id)));
  assert(!store.menu("main_1963").some(p => p.key === "team-elimination"));
});

test("Season 3 VS Bots is hidden until implemented and cannot be saved as a PvE playlist", t => {
  const { store } = setup(t);
  assert(!store.forBuild("s02_65").some(p => p.screen === 6 || p.screen === 7));
  assert(!store.forBuild("main_1963").some(p => p.screen === 6));
  assert(!store.menu("main_1963").some(p => p.key === "vs-bots-arena"));
  const tdm = store.forBuild("main_1963").find(p => p.key === "tdm");
  assert.throws(() => store.save("main_1963", { ...tdm, key: "custom-pve", revision: null, screen: 6, maximumPlayers: 6 }), /Invalid playlist/);
});

test("synced-playlists.ini overrides local server.ini playlists and locks local edits until removed", t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-synced-playlists-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const localIni = path.join(dir, "server.ini");
  const syncedIni = path.join(dir, "synced-playlists.ini");
  fs.writeFileSync(localIni, "[Server]\nName=Community\n", "utf8");
  const store = new Playlists(localIni, syncedIni);
  assert.equal(store.isSynced(), false);
  const tdm = store.forBuild("main_1963").find(p => p.key === "tdm");
  fs.writeFileSync(syncedIni, `[Playlist season3.tdm]\nid=${tdm.id}\nname=Official Synced TDM\nenabled=true\nmodes=tdm\nmaps=arena\nscreen=3\nminimumplayers=2\nmaximumplayers=12\n`, "utf8");
  assert.equal(store.isSynced(), true);
  assert.equal(store.forBuild("main_1963").find(p => p.key === "tdm").name, "Official Synced TDM");
  assert.throws(() => store.save("main_1963", { ...tdm, name: "Local Edit" }), /synced from the central server/i);
  fs.unlinkSync(syncedIni);
  assert.equal(store.isSynced(), false);
  assert.equal(store.forBuild("main_1963").find(p => p.key === "tdm").name, tdm.name);
});
