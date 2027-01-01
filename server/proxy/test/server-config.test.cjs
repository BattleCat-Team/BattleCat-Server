const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");
const { loadServerConfig, sessionEnvironment } = require("../../config.cjs");
const { loadSettings } = require("../src/settings.cjs");
const { spawnSync } = require("node:child_process");
const { createHash } = require("node:crypto");

function directory(t, settings) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "revival host settings "));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.writeFileSync(path.join(root, "server.ini"), `[Server]\n${settings}`);
  return root;
}

test("named playlist settings cannot override the host's server name or access mode", t => {
  const root = directory(t, "Name=Host\nMode=open\n[Playlist season3.custom-1]\nName=Playlist\nModes=tdm\n");
  const settings = loadServerConfig(root, {});
  assert.equal(settings.name,"Host");
  assert.equal(settings.mode,"open");
});

test("server settings separate listen addresses from addresses advertised to players", t => {
  const root = directory(t, "Mode=open\nListenAddress=0.0.0.0\nPublicAddress=192.0.2.10\nProxyPort=12005\n");
  const settings = loadServerConfig(root, {});
  assert.equal(settings.listenAddress, "0.0.0.0");
  assert.equal(settings.publicAddress, "192.0.2.10");
  assert.equal(settings.publicBackendUrl, "https://192.0.2.10");
  assert.equal(settings.proxyPort, 12005);
  assert.equal(settings.mode, "open");
  assert.equal(loadServerConfig(root, { AUTH_MODE: "accounts" }).mode, "accounts");
});

test("operator URLs allow independent backends and malformed settings fail at startup", t => {
  const root = directory(t, "PublicAddress=192.0.2.20\nPublicBackendURL=https://community.example\nMode=accounts\n");
  assert.equal(loadServerConfig(root, {}).publicBackendUrl, "https://community.example");
  for (const overrides of [{ AUTH_MODE: "typo" }, { XD_PUBLIC_ADDRESS: "0.0.0.0" }, { XD_PROXY_PORT: "65535" },
    { XD_LISTEN_ADDRESS: "bad\naddress" }, { PUBLIC_BACKEND_URL: "http://example.com" }, { PORT: "443garbage" }])
    assert.throws(() => loadServerConfig(root, overrides));
});

test("Practice settings have working defaults, accept the documented values and reject the rest", t => {
  assert.deepEqual(loadServerConfig(directory(t, ""), {}).practice,
    { sessionMinutes: 60, loadoutChange: "immediate", playersPerWorld: 1, zombieHorde: "rabbidhunt" });
  const root = directory(t, "[Practice]\nSessionMinutes=15\nLoadoutChange=Respawn\nPlayersPerWorld=16\nZombieHorde=Ready\n");
  assert.deepEqual(loadServerConfig(root, {}).practice, { sessionMinutes: 15, loadoutChange: "respawn", playersPerWorld: 16, zombieHorde: "ready" });
  assert.equal(loadServerConfig(root, { XD_GAMESERVER_PRACTICE_SESSION_MINUTES: "90" }).practice.sessionMinutes, 90);
  for (const overrides of [{ XD_GAMESERVER_PRACTICE_SESSION_MINUTES: "0" }, { XD_GAMESERVER_PRACTICE_SESSION_MINUTES: "1441" },
    { XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE: "later" }, { XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD: "0" },
    { XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD: "65" }, { XD_GAMESERVER_PRACTICE_ZOMBIE_HORDE: "on" }])
    assert.throws(() => loadServerConfig(root, overrides));
});

test("hit checks block by default and can only log", t => {
  assert.equal(loadServerConfig(directory(t, ""), {}).antiCheat.hitChecks, "block");
  assert.equal(loadServerConfig(directory(t, "[AntiCheat]\nHitChecks=Log\n"), {}).antiCheat.hitChecks, "log");
  assert.throws(() => loadServerConfig(directory(t, ""), { XD_GAMESERVER_HIT_CHECKS: "off" }));
});

test("the noclip lock only logs unless the host turns it on", t => {
  assert.equal(loadServerConfig(directory(t, ""), {}).antiCheat.noclipLock, "log");
  assert.equal(loadServerConfig(directory(t, "[AntiCheat]\nNoclipLock=Block\n"), {}).antiCheat.noclipLock, "block");
  assert.throws(() => loadServerConfig(directory(t, ""), { XD_GAMESERVER_NOCLIP_LOCK: "off" }));
});

test("matches are recorded only up to the disk space the host allows", t => {
  assert.equal(loadServerConfig(directory(t, ""), {}).logging.matchRecordingsMB, 0);
  assert.equal(loadServerConfig(directory(t, "[Logging]\nMatchRecordingsMB=4096\n"), {}).logging.matchRecordingsMB, 4096);
  assert.throws(() => loadServerConfig(directory(t, ""), { XD_MATCH_RECORDINGS_MB: "lots" }));
  const settings = loadServerConfig(directory(t, ""), {});
  assert.equal(sessionEnvironment(path.join(settings.logDirectory, "session-1"), {}, settings).XD_MATCH_RECORDINGS_DIR, path.join(settings.logDirectory, "recordings"));
});

test("movement packets are off unless the host turns each part on", t => {
  assert.deepEqual({ ...loadServerConfig(directory(t, ""), {}).network },
    { addressCheck: "auto", datagramMovement: false, datagramInput: false, compactFormat: false, positionRounding: false });
  const root = directory(t, "[Network]\nDatagramMovement=true\nCompactFormat=true\n");
  assert.deepEqual({ ...loadServerConfig(root, { XD_DATAGRAM_INPUT: "1", XD_COMPACT_FORMAT: "false" }).network },
    { addressCheck: "auto", datagramMovement: true, datagramInput: true, compactFormat: false, positionRounding: false });
  assert.throws(() => loadServerConfig(root, { XD_POSITION_ROUNDING: "maybe" }));
});

test("the address check is automatic unless the host chooses", t => {
  const root = directory(t, "[Network]\nAddressCheck=Always\n");
  const settings = loadServerConfig(root, {});
  assert.equal(settings.network.addressCheck, "always");
  assert.equal(sessionEnvironment(path.join(settings.logDirectory, "session-1"), {}, settings).XD_ADDRESS_CHECK, "always");
  assert.equal(loadServerConfig(root, { XD_ADDRESS_CHECK: "Off" }).network.addressCheck, "off");
  assert.throws(() => loadServerConfig(root, { XD_ADDRESS_CHECK: "true" }));
});

test("match lobby lifetime comes from host settings and rejects invalid limits", t => {
  assert.equal(loadServerConfig(directory(t, ""), {}).lobbyMinutes, 15);
  const root = directory(t, "[Matches]\nLobbyMinutes=45\n");
  assert.equal(loadServerConfig(root, {}).lobbyMinutes, 45);
  assert.equal(loadServerConfig(root, { XD_MATCH_LOBBY_MINUTES: "60" }).lobbyMinutes, 60);
  for (const value of ["0", "1441", "1.5", "later"])
    assert.throws(() => loadServerConfig(root, { XD_MATCH_LOBBY_MINUTES: value }));
});

test("BotXpMultiplier defaults to the original 0.25 VS Bots multiplier and validates 0.0..=1.0", t => {
  assert.equal(loadServerConfig(directory(t, ""), {}).botXpMultiplier, 0.25);
  assert.equal(loadServerConfig(directory(t, "[Matches]\nBotXpMultiplier=0.5\n"), {}).botXpMultiplier, 0.5);
  assert.equal(loadServerConfig(directory(t, ""), { XD_MATCH_BOT_XP_MULTIPLIER: "0" }).botXpMultiplier, 0);
  assert.equal(loadServerConfig(directory(t, ""), { XD_MATCH_BOT_XP_MULTIPLIER: "1.0" }).botXpMultiplier, 1);
  for (const value of ["-0.1", "1.01", "2", "half", ""])
    assert.throws(() => loadServerConfig(directory(t, ""), { XD_MATCH_BOT_XP_MULTIPLIER: value }));
});

test("CollisionImprovements defaults to true and validates true/false", t => {
  assert.equal(loadServerConfig(directory(t, ""), {}).collisionImprovements, true);
  assert.equal(loadServerConfig(directory(t, "[Matches]\nCollisionImprovements=false\n"), {}).collisionImprovements, false);
  assert.equal(loadServerConfig(directory(t, ""), { XD_COLLISION_IMPROVEMENTS: "0" }).collisionImprovements, false);
  assert.equal(loadServerConfig(directory(t, ""), { XD_COLLISION_IMPROVEMENTS: "1" }).collisionImprovements, true);
  for (const value of ["yes", "maybe", ""])
    assert.throws(() => loadServerConfig(directory(t, ""), { XD_COLLISION_IMPROVEMENTS: value }));
});

test("[Federation] defaults to standalone and validates central/node settings", t => {
  assert.equal(loadServerConfig(directory(t, ""), {}).federation.role, "standalone");
  const central = loadServerConfig(directory(t, "[Federation]\nRole=central\nMongoURL=mongodb://mongo:27017\nRedisURL=redis://redis:6379\n"), {});
  assert.equal(central.federation.role, "central");
  assert.equal(central.federation.mongoUrl, "mongodb://mongo:27017");
  assert.equal(central.federation.redisUrl, "redis://redis:6379");
  assert.throws(() => loadServerConfig(directory(t, "[Federation]\nRole=node\n"), {}));
  const node = loadServerConfig(directory(t, "[Federation]\nRole=node\nCentralURL=https://central.example\nNodeKey=bc_node_abc\n"), {});
  assert.equal(node.federation.role, "node");
  assert.equal(node.federation.centralUrl, "https://central.example");
});

test("each season uses its own default port and host/environment overrides", t => {
  for (const [season, port] of [[2, 20002], [3, 20003]]) {
    const current = directory(t, `Season${season}Port=23002\n`);
    assert.equal(loadServerConfig(current, {}).gamePorts[`season${season}`], 23002);
    assert.equal(loadServerConfig(current, { [`XD_GAMESERVER_SEASON${season}_PORT`]: "24002" }).gamePorts[`season${season}`], 24002);
    assert.equal(loadServerConfig(directory(t, ""), {}).gamePorts[`season${season}`], port);
  }
});

test("build restrictions select the advertised endpoints and actual game server listeners", t => {
  const root = directory(t, "AllowedBuilds=main_1963,s02_65,main_1963\n");
  assert.deepEqual(loadServerConfig(root, {}).allowedBuilds, ["main_1963", "s02_65"]);
  assert.deepEqual(loadServerConfig(root, { XD_ALLOWED_BUILDS: "all" }).allowedBuilds, ["main_1963", "s02_65"]);
  for (const value of ["", "main_196", "s02_650", "all,s02_65", "main_1963,", "*"])
    assert.throws(() => loadServerConfig(root, { XD_ALLOWED_BUILDS: value }));
  // Season 2's data pack is installed, Season 3's is not.
  const data = fs.mkdtempSync(path.join(os.tmpdir(), "revival data packs "));
  t.after(() => fs.rmSync(data, { recursive: true, force: true }));
  fs.cpSync(path.resolve(__dirname, "../../../data/builds"), path.join(data, "builds"), { recursive: true });
  const collision = path.join(data, "collision/season2/arena.bccol");
  fs.mkdirSync(path.dirname(collision), { recursive: true });
  fs.mkdirSync(path.join(data, "packs"));
  fs.writeFileSync(collision, "collision");
  fs.writeFileSync(path.join(data, "packs/season2.json"), JSON.stringify({ build: "s02_65", version: 1,
    files: { "collision/arena.bccol": createHash("sha256").update("collision").digest("hex") } }));
  const served = allowed => {
    const result = spawnSync(process.execPath, ["-e", `const c=require(${JSON.stringify(path.resolve(__dirname, "../../config.cjs"))});
      console.log(JSON.stringify({ builds:c.gameServerBuilds, endpoints:c.sessionEnvironment("logs").XD_GAMESERVER_ENDPOINTS, unserved:c.unservedBuilds }));`],
      { env: { ...process.env, XD_DATA_DIR: data, XD_ALLOWED_BUILDS: allowed, XD_GAMESERVER_ADDRESS: "192.0.2.44" }, encoding: "utf8" });
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  };
  for (const allowed of ["s02_65", "all"]) {
    const config = served(allowed);
    assert.deepEqual(config.builds.map(build => build.name), ["season2"]);
    assert.equal(config.endpoints, `s02_65=192.0.2.44:${config.builds[0].port}`);
  }
  assert.deepEqual(served("all").unserved, [{ build: "season3", reason: "its data pack is not installed" }]);
  fs.writeFileSync(collision, "changed");
  const outdated = served("s02_65");
  assert.deepEqual(outdated.builds, []);
  assert.deepEqual(outdated.unserved, [{ build: "season2", reason: "its data pack is incomplete or changed" }]);
});

test("[Unlocks] gives every player whole store item categories and locks everything by default", t => {
  assert.deepEqual(loadServerConfig(directory(t, ""), {}).unlocks, []);
  const root = directory(t, "Name=Unlock test\n[Unlocks]\nOutfits=true\nweaponskins=TRUE\nBadges=false\n");
  const settings = loadServerConfig(root, {});
  assert.deepEqual(settings.unlocks, ["Outfits", "WeaponSkins"]);
  assert.equal(settings.name, "Unlock test");
  assert.deepEqual(loadServerConfig(root, { XD_UNLOCKS: "Badges" }).unlocks, ["Badges"]);
  for (const unlocks of ["Hats=false", "Outfits=yes"])
    assert.throws(() => loadServerConfig(directory(t, `[Unlocks]\n${unlocks}\n`), {}));
  assert.throws(() => loadServerConfig(root, { XD_UNLOCKS: "Hats" }));
});

test("[Developer] switches are off by default and reject unknown keys and values", t => {
  assert.deepEqual(loadServerConfig(directory(t, ""), {}).developer, { unreleasedStoreItems: false });
  const root = directory(t, "[Developer]\nunreleasedstoreitems=TRUE\n");
  assert.equal(loadServerConfig(root, {}).developer.unreleasedStoreItems, true);
  assert.equal(loadServerConfig(root, { XD_UNRELEASED_STORE_ITEMS: "false" }).developer.unreleasedStoreItems, false);
  for (const developer of ["UnreleasedMaps=true", "UnreleasedStoreItems=yes"])
    assert.throws(() => loadServerConfig(directory(t, `[Developer]\n${developer}\n`), {}));
});

test("backend settings reject malformed limits, flags, logging levels and public WebSocket URLs", t => {
  for (const setting of ["DiscordURL=http://example.com", "DiscordURL=https://user:pass@example.com", "GitHubURL=github.com/x",
    "SessionSeconds=30", "SessionSeconds=3600seconds", "MaxBodyBytes=0", "ResponseLatencyMs=5001",
    "RegistrationEnabled=maybe", "DiscoveryMode=maybe", "DiscoveryStatus=600", "RequestBodies=maybe", "Level=verbose",
    "PublicWebSocketURL=https://example.com", "PublicWebSocketURL=wss://example.com/path"])
    assert.throws(() => loadServerConfig(directory(t, setting), {}), setting);
});


test("the overlay's Discord and GitHub links are optional HTTPS addresses", t => {
  const empty = loadServerConfig(directory(t, ""), {}).backend;
  assert.deepEqual([empty.discordUrl, empty.githubUrl], ["", ""]);
  const ini = "[Server]\nDiscordURL=https://discord.gg/battlecat\nGitHubURL=https://github.com/BattleCat-Team/BattleCat\n";
  const links = loadServerConfig(directory(t, ini), {}).backend;
  assert.deepEqual([links.discordUrl, links.githubUrl], ["https://discord.gg/battlecat", "https://github.com/BattleCat-Team/BattleCat"]);
});

test("map voting duration is host policy with bounded INI and environment overrides", t => {
  const root = directory(t, "[Matches]\nVotingSeconds=40\n");
  assert.equal(loadServerConfig(directory(t, ""), {}).votingSeconds, 25);
  assert.equal(loadServerConfig(root, {}).votingSeconds, 40);
  assert.equal(loadServerConfig(root, { XD_MATCH_VOTING_SECONDS: "60" }).votingSeconds, 60);
  for (const value of ["0", "121", "5.1", "later"])
    assert.throws(() => loadServerConfig(root, { XD_MATCH_VOTING_SECONDS: value }));
});

test("bots default to random unless the host picks another preset or turns them off", t => {
  assert.equal(loadServerConfig(directory(t, ""), {}).bots, "random");
  assert.equal(loadServerConfig(directory(t, "[Matches]\nBots=Off\n"), {}).bots, "off");
  assert.equal(loadServerConfig(directory(t, "[Matches]\nBots=Strong\n"), {}).bots, "strong");
  assert.equal(loadServerConfig(directory(t, "[Matches]\nBots=Random\n"), {}).bots, "random");
  assert.equal(loadServerConfig(directory(t, ""), { XD_MATCH_BOTS: "Weak" }).bots, "weak");
  assert.throws(() => loadServerConfig(directory(t, "[Matches]\nBots=Fill\n"), {}));
});

test("group play-token delay holds BC_WaitForModeStage for frontend streaming instead of delaying post-join runtime streams", () => {
  const env = sessionEnvironment(os.tmpdir(), {});
  const key = { XD_MATCHMAKING_KEY: "00".repeat(32) };
  assert.equal(env.XD_GROUP_TOKEN_RESPONSE_DELAY_MS, "6000");
  assert.equal(env.XD_MENU_RETURN_DELAY_MS, "7500");
  assert.equal(env.XD_GAMESERVER_RUNTIME_DELAY_MS, "250");
  assert.equal(loadSettings({ ...key, XD_GROUP_TOKEN_RESPONSE_DELAY_MS: "6000" }).groupTokenDelayMs, 6000);
  assert.equal(loadSettings({ ...key, XD_GROUP_TOKEN_RESPONSE_DELAY_MS: "6000" }).menuReturnDelayMs, 6000);
  assert.equal(loadSettings({ ...key, XD_GROUP_TOKEN_RESPONSE_DELAY_MS: "6000", XD_MENU_RETURN_DELAY_MS: "7500" }).menuReturnDelayMs, 7500);
  assert.equal(loadSettings({ ...key, XD_GROUP_TOKEN_RESPONSE_DELAY_MS: "20000" }).groupTokenDelayMs, 20000);
  assert.equal(loadSettings({ ...key, XD_MENU_RETURN_DELAY_MS: "20000" }).menuReturnDelayMs, 20000);
  assert.throws(() => loadSettings({ ...key, XD_GROUP_TOKEN_RESPONSE_DELAY_MS: "20001" }));
  assert.throws(() => loadSettings({ ...key, XD_MENU_RETURN_DELAY_MS: "20001" }));
});

test("[Federation] node mode enforces HitChecks=Block, allows delegated Discord mode without secrets, and parses opt-in sync flags", t => {
  const nodeIni = [
    "[Server]",
    "Mode=discord",
    "[AntiCheat]",
    "HitChecks=Block",
    "[Federation]",
    "Role=node",
    "CentralURL=https://185.246.152.87",
    "NodeKey=bc_node_testkey",
    "SyncProgression=true",
    "SyncPlaylists=true",
    "SyncFriends=false",
  ].join("\n");
  const cfg = loadServerConfig(directory(t, nodeIni), {});
  assert.equal(cfg.mode, "discord");
  assert.equal(cfg.federation.role, "node");
  assert.deepEqual(cfg.federation.sync, { progression: true, playlists: true, friends: false });
  assert.equal(cfg.antiCheat.hitChecks, "block");
  assert.throws(() => loadServerConfig(directory(t, nodeIni.replace("HitChecks=Block", "HitChecks=Log")), {}), /HitChecks must be Block/);
});

test("[Extensions] validates hub port, secret length and region, and ignores the removed SpilloverSeconds", t => {
  const def = loadServerConfig(directory(t, ""), {}).extensions;
  assert.equal(def.enabled, false);
  assert.equal(def.port, 11009);
  assert.equal(def.region, "EU");
  const okIni = "[Extensions]\nEnabled=true\nPort=11019\nRegion=EU\nLabel=EU (Main)\nSecret=0123456789abcdef\nSpilloverSeconds=15\n";
  const cfg = loadServerConfig(directory(t, okIni), {}).extensions;
  assert.equal(cfg.enabled, true);
  assert.equal(cfg.port, 11019);
  assert.throws(() => loadServerConfig(directory(t, "[Extensions]\nEnabled=true\nSecret=short\n"), {}), /at least 16 characters/);
});
