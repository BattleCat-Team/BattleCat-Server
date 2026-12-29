"use strict";
const { ExtensionAlerts, discordPost } = require("../src/extension-alerts.cjs");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const tls = require("node:tls");
const { test } = require("node:test");
const { randomUUID } = require("node:crypto");
const { proxyList, regionProxyId } = require("../src/proxy-list.cjs");
const { Reader } = require("../src/wire.cjs");
const { ExtensionHub } = require("../src/extensions.cjs");
const { Matchmaking } = require("../src/matchmaking.cjs");
const { MatchAllocations } = require("../src/match-allocation.cjs");
const { Playlists } = require("../src/playlists.cjs");
const { issueTicket, ticketKey } = require("../src/tickets.cjs");
const { nativeGuid } = require("../src/match-catalog.cjs");

const CERTS_DIR = path.resolve(__dirname, "../../certs");
const SERVER_INI = path.resolve(__dirname, "../../server.ini");

function connectTls(port) {
  return new Promise((resolve, reject) => {
    const sock = tls.connect({ host: "127.0.0.1", port, rejectUnauthorized: false }, () => resolve(sock));
    sock.on("error", reject);
  });
}

function nextLine(sock) {
  return new Promise((resolve, reject) => {
    let buf = "";
    const onData = (chunk) => {
      buf += chunk.toString("utf8");
      const idx = buf.indexOf("\n");
      if (idx >= 0) {
        sock.off("data", onData);
        sock.off("error", reject);
        resolve(JSON.parse(buf.slice(0, idx)));
      }
    };
    sock.on("data", onData);
    sock.on("error", reject);
  });
}

test("ExtensionHub authenticates workers, routes closest VPS, and keeps a playlist search in its region", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-ext-"));
  let now = Date.now();
  const key = ticketKey("11".repeat(32));
  const state = {
    issuedTokens: new Map(),
    matches: new Map(),
    groupChannels: new Set(),
    hosting: { dedicated: true, p2p: false },
  };
  const settings = {
    listenAddress: "127.0.0.1",
    publicAddress: "185.246.152.87",
    authDirectory: dir,
    matchKey: key,
    extensions: {
      port: 0,
      secret: "super-secret-extension-key-1234",
      localRegion: "EU",
      localLabel: "EU (Main)",
      localPingPort: 443,
      tlsCert: path.join(CERTS_DIR, "probe-server.pem"),
      tlsKey: path.join(CERTS_DIR, "probe-server-key.pem"),
      rules: { XD_GAMESERVER_HIT_CHECKS: "Block", XD_GAMESERVER_TICK_RATE: "30" },
    },
  };
  const hub = new ExtensionHub({
    settings,
    state,
    run: () => ({ ok: true }),
    backend: async (line) => ({ echoed: line }),
    clock: () => now,
  });
  const port = await hub.listen();
  const sockets = [];
  t.after(async () => {
    for (const s of sockets) s.destroy();
    await hub.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });

  // 1) Wrong secret is refused.
  const bad = await connectTls(port);
  sockets.push(bad);
  bad.write(JSON.stringify({ t: "hello", protocol: 1, secret: "wrong-secret", id: "na-1", region: "NA-East", publicAddress: "203.0.113.10", pingPort: 20001, endpoints: { main_1963: 20003 } }) + "\n");
  const refused = await nextLine(bad);
  assert.equal(refused.t, "refused");

  // 2) Valid NA-East worker registers and publishes extensions.json.
  const na = await connectTls(port);
  sockets.push(na);
  na.write(JSON.stringify({
    t: "hello",
    protocol: 1,
    secret: settings.extensions.secret,
    id: "na-east-1",
    region: "NA-East",
    label: "North America (East)",
    publicAddress: "203.0.113.10",
    pingPort: 20001,
    endpoints: { main_1963: 20003 },
    maxWorlds: 128,
    run: "ab".repeat(16),
  }) + "\n");
  const welcome = await nextLine(na);
  assert.equal(welcome.t, "welcome");
  assert.equal(welcome.rules.XD_GAMESERVER_HIT_CHECKS, "Block");

  const published = JSON.parse(fs.readFileSync(path.join(dir, "extensions.json"), "utf8"));
  assert.equal(published.regions.length, 2);
  assert.ok(published.regions.some((r) => r.id === "local" && r.region === "EU"));
  assert.ok(published.regions.some((r) => r.id === "na-east-1" && r.region === "NA-East"));

  // 3) Menu placement chooses lowest ping (and honors manual override).
  const localEndpoint = { address: "185.246.152.87", port: 20003, connectionType: 1 };
  const naPlayer = { claims: { appBuildId: "main_1963", pings: { local: 110, "na-east-1": 18 } } };
  const euPlayer = { claims: { appBuildId: "main_1963", pings: { local: 20, "na-east-1": 105 } } };
  const manualOverride = { claims: { appBuildId: "main_1963", region: "local", pings: { local: 110, "na-east-1": 18 } } };
  assert.equal(hub.endpointForPlayer(naPlayer, () => localEndpoint).address, "203.0.113.10");
  assert.equal(hub.endpointForPlayer(euPlayer, () => localEndpoint).address, "185.246.152.87");
  assert.equal(hub.endpointForPlayer(manualOverride, () => localEndpoint).address, "185.246.152.87");

  // 4) Linked console ask works (backend echo + proxy admitLinked).
  const profileId = randomUUID();
  const gameSessionId = randomUUID();
  const authToken = "auth-tok-1";
  state.issuedTokens.set(authToken, {
    expires: now + 60_000,
    claims: { sid: randomUUID(), profileId, gameSessionId, nameOnPlatform: "Pilot", appBuildId: "main_1963" },
  });
  const joinTicket = issueTicket(key, "menu", "main_1963", authToken, { profile: profileId, name: "Pilot" }, Math.floor(now / 1000));
  na.write(JSON.stringify({ t: "ask", id: 7, to: "proxy", line: `admit ${authToken} ${joinTicket} main_1963` }) + "\n");
  const admitReply = await nextLine(na);
  assert.equal(admitReply.t, "answer");
  assert.equal(admitReply.id, 7);
  assert.equal(admitReply.ok.profile, profileId);
  const askHub = async (to, line) => {
    na.write(JSON.stringify({ t: "ask", id: 8, to, line }) + "\n");
    return nextLine(na);
  };
  assert.deepEqual((await askHub("backend", `player ${profileId} main_1963`)).ok, { echoed: `player ${profileId} main_1963` });
  for (const [to, line] of [["backend", `delete ${profileId}`], ["backend", ` ban ${profileId}`], ["backend", "help"],
    ["proxy", "match-stop 1"], ["proxy", "playlist-save {}"], ["constructor", "player"]]) {
    assert.ok((await askHub(to, line)).error, `${to}: ${line}`);
  }

  // 5) A playlist search stays in its region; Quick Play fills lobbies of other regions; MatchAllocations hosts the match on the optimal extension VPS.
  const playlists = new Playlists(SERVER_INI);
  const matchmaking = new Matchmaking({
    limit: 64,
    lobbyMs: 600_000,
    votingMs: 25_000,
    playerWaitMs: 30_000,
    bots: true,
    playlists,
    extensions: hub,
    clock: () => now,
  });
  const allocations = new MatchAllocations({
    matchmaking,
    matches: state.matches,
    issuedTokens: state.issuedTokens,
    key,
    gameServer: () => localEndpoint,
    groupChannels: state.groupChannels,
    extensions: hub,
    hosting: { dedicated: true, p2p: false },
    clock: () => now,
  });
  const tdm = playlists.forBuild("main_1963").find((p) => p.key === "tdm");
  const search = [{ id: nativeGuid(tdm.id) }];
  const quickPlay = playlists.forBuild("main_1963").filter((p) => p.enabled && p.playable && p.screen === 3).map((p) => ({ id: nativeGuid(p.id) }));

  const mkPlayer = (name, pings) => {
    const pid = randomUUID();
    const gsid = randomUUID();
    const tok = `tok-${name}`;
    const auth = { expires: now + 600_000, claims: { sid: randomUUID(), profileId: pid, gameSessionId: gsid, nameOnPlatform: name, appBuildId: "main_1963", pings } };
    state.issuedTokens.set(tok, auth);
    return { channel: { push() {} }, auth, tok };
  };

  // Player A (NA) creates an NA-East lobby.
  const pA = mkPlayer("NA1", { local: 115, "na-east-1": 22 });
  matchmaking.join(pA.channel, pA.auth, search, pA.tok);
  assert.equal(matchmaking.lobbies.size, 1);
  const naLobby = [...matchmaking.lobbies.values()][0];
  assert.equal(naLobby.region, "NA-East");

  // Player B (EU) searches the same playlist, even after a long wait -> gets own EU lobby instead of the high-ping NA lobby.
  now += 25_000;
  const pB = mkPlayer("EU1", { local: 19, "na-east-1": 108 });
  matchmaking.join(pB.channel, pB.auth, search, pB.tok);
  assert.equal(matchmaking.lobbies.size, 2);

  // Without the EU lobby, an EU player's Quick Play joins the waiting NA lobby at once.
  matchmaking.leave(pB.channel);
  assert.equal(matchmaking.lobbies.size, 1);
  const pC = mkPlayer("EU2", { local: 21, "na-east-1": 102 });
  matchmaking.join(pC.channel, pC.auth, quickPlay, pC.tok);
  assert.equal(matchmaking.lobbies.size, 1);
  assert.equal(naLobby.members.size, 2);

  // Add a second NA player so NA-East has lower average ping -> match starts on NA-East extension VPS!
  const pD = mkPlayer("NA2", { local: 120, "na-east-1": 16 });
  matchmaking.join(pD.channel, pD.auth, search, pD.tok);
  matchmaking.startVoting(naLobby.id);
  matchmaking.finishVoting(naLobby.id, 0);
  const started = allocations.start(naLobby.id, true);
  assert.equal(started.extensionId, "na-east-1");
  assert.equal(started.region, "NA-East");
  assert.equal(state.matches.get(pA.auth.claims.gameSessionId).endpoint.address, "203.0.113.10");
  assert.equal(state.matches.get(pC.auth.claims.gameSessionId).endpoint.address, "203.0.113.10");
  // The location blob opens the game information: its length, then the proxy ID that stands for US East.
  assert.equal(state.matches.get(pA.auth.claims.gameSessionId).gameInfo.readUInt32LE(1), 103);
});

test("the proxy list names the regions only when regional servers are on", () => {
  const settings = { publicAddress: "192.0.2.1", proxyPort: 11005, pingPort: 11006, proxyId: 0 };
  const rows = (extensions) => {
    const list = proxyList({ ...settings, extensions });
    const reader = new Reader(list.subarray(list.indexOf(settings.publicAddress) + settings.publicAddress.length));
    const found = Array.from({ length: reader.number() }, () => Array.from({ length: 5 }, () => reader.number()));
    reader.done();
    return found;
  };
  assert.deepEqual(rows(null), [[0, 11005, 0, 0, 0], [0, 11006, 0, 1, 0]]);
  const regional = rows({ localRegion: "EU" });
  assert.deepEqual(regional.slice(0, 2), [[0, 11005, 0, 0, 5], [0, 11006, 0, 1, 5]]);
  assert.deepEqual(regional.find((row) => row[2] === regionProxyId("NA-East")), [0, 11006, 103, 1, 3]);
  assert.equal(regionProxyId("us-east"), 103);
  assert.equal(regionProxyId("Moon"), 0);
});

const BUILD = "main_1963";
const LOCAL = { address: "185.246.152.87", port: 20003, connectionType: 1 };

/// A hub with a US worker, a player in its menu and two players in a match on it.
async function outage(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-outage-"));
  const key = ticketKey("22".repeat(32));
  const world = { now: Date.now(), alive: true, granted: [], events: [], sockets: [], posts: [] };
  const clock = () => world.now;
  const state = { issuedTokens: new Map(), matches: new Map(), groupChannels: new Set(), hosting: { dedicated: true, p2p: false } };
  const settings = { listenAddress: "127.0.0.1", publicAddress: LOCAL.address, authDirectory: dir, matchKey: key, gameServer: () => LOCAL,
    extensions: { port: 0, secret: "super-secret-extension-key-1234", localRegion: "EU", localLabel: "EU (Main)",
      tlsCert: path.join(CERTS_DIR, "probe-server.pem"), tlsKey: path.join(CERTS_DIR, "probe-server-key.pem"), rules: {} } };
  const hub = new ExtensionHub({ settings, state, run: (line) => ({ ran: line }), clock, alive: async () => world.alive,
    post: (text) => world.posts.push(text), backend: async (line) => { world.granted.push(line); return {}; }, log: (event, fields) => world.events.push({ event, ...fields }) });
  const port = await hub.listen();
  clearInterval(hub.timer);
  const playlists = new Playlists(SERVER_INI);
  const menu = (session) => hub.endpointForPlayer(session, LOCAL);
  state.matchmaking = new Matchmaking({ limit: 64, lobbyMs: 600_000, votingMs: 25_000, playerWaitMs: 30_000, bots: true, playlists, extensions: hub, clock });
  state.allocations = new MatchAllocations({ matchmaking: state.matchmaking, matches: state.matches, issuedTokens: state.issuedTokens, key,
    gameServer: menu, matchServer: () => LOCAL, groupChannels: state.groupChannels, extensions: hub, hosting: state.hosting, clock });
  t.after(async () => {
    for (const socket of world.sockets) socket.destroy();
    await hub.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const worker = async (run = "cd".repeat(16), version = "", answer = "welcome") => {
    const socket = await connectTls(port);
    world.sockets.push(socket);
    const ask = async (message) => { socket.write(`${JSON.stringify(message)}\n`); return nextLine(socket); };
    const welcome = await ask({ t: "hello", protocol: 1, secret: settings.extensions.secret, id: "na-east-1", region: "NA-East",
      publicAddress: "203.0.113.10", pingPort: 20001, endpoints: { [BUILD]: 20003 }, run, version });
    assert.equal(welcome.t, answer);
    let id = 0;
    return { socket, welcome, console: (to, line) => ask({ t: "ask", id: ++id, to, line }),
      ping: (fields = {}) => ask({ t: "ping", at: 0, worlds: 1, players: 2, ...fields }), send: (message) => socket.write(`${JSON.stringify(message)}\n`) };
  };
  const player = (name, pings = { local: 120, "na-east-1": 20 }) => {
    const token = `login-${name}`, sent = [];
    const session = { expires: world.now + 3_600_000, menuTokenSeq: 1, claims: { sid: randomUUID(), profileId: randomUUID(), gameSessionId: randomUUID(),
      nameOnPlatform: name, appBuildId: BUILD, pings } };
    state.issuedTokens.set(token, session);
    state.groupChannels.add({ groupSession: session, groupToken: token, playTokenRequest: Buffer.alloc(32, 1), channel: 1, push: (data) => sent.push(data.toString("latin1")) });
    session.menuWorker = menu(session).worker;
    const { profileId: profile, gameSessionId } = session.claims;
    const admit = (link, purpose) => link.console("proxy", `admit ${token} ${issueTicket(key, purpose, BUILD, token, { profile, name })} ${BUILD}`);
    return { token, session, profile, gameSessionId, sent, admit };
  };
  const unranked = () => playlists.forBuild(BUILD).filter((playlist) => playlist.enabled && playlist.playable && playlist.screen === 3);
  const join = (token, session, lists) => state.matchmaking.join({ push() {} }, session, lists.map((playlist) => ({ id: nativeGuid(playlist.id) })), token);
  const match = (players, quickPlay = false) => {
    const tdm = playlists.forBuild(BUILD).find((playlist) => playlist.key === "tdm");
    for (const { session, token } of players) {
      join(token, session, quickPlay || state.matchmaking.lobbies.size ? unranked() : [tdm]);
    }
    const [lobby] = state.matchmaking.lobbies.values();
    state.matchmaking.startVoting(lobby.id);
    state.matchmaking.finishVoting(lobby.id, 0);
    return state.allocations.start(lobby.id, true);
  };
  const settle = async (ready) => {
    for (let wait = 0; !ready(); wait++) { assert.ok(wait < 200, "timed out"); await new Promise((resolve) => setTimeout(resolve, 5)); }
  };
  /// Passes time in the hub's steps, letting its probes answer.
  const pass = async (seconds) => { for (let i = 0; i < seconds; i++) { world.now += 1000; hub.tick(); await new Promise((resolve) => setImmediate(resolve)); } };
  return { world, state, settings, hub, playlists, unranked, join, worker, player, match, settle, pass, menu, lost: () => world.events.filter(({ event }) => event === "extension-lost") };
}

test("players of a dead extension server keep their XP and return to a menu elsewhere", async (t) => {
  const { world, state, hub, worker, player, match, pass, menu, lost } = await outage(t);
  const us = await worker();
  const idle = player("Idle"), one = player("One"), two = player("Two");
  assert.equal((await idle.admit(us, "menu")).ok.profile, idle.profile);
  const running = match([one, two]);
  assert.equal(running.extensionId, "na-east-1");
  for (const { admit } of [one, two]) assert.equal((await admit(us, `match-${running.id}`)).ok.match.id, running.id);
  us.send({ t: "progress", match: running.id, players: { [one.profile]: { xp: 700, weapons: {}, characters: {} }, [two.profile]: { xp: 90_000_000 }, [idle.profile]: { xp: 500 } } });
  await us.ping();
  world.now += 60_000;
  await us.ping();

  // The server hangs: its link stays open, but neither it nor its ping port answers.
  world.alive = false;
  await pass(4);
  assert.equal(menu(idle.session), LOCAL, "new players already go elsewhere");
  await pass(3);
  assert.equal(lost().length, 1);
  assert.equal(lost()[0].returned, 3);
  for (const { sent } of [idle, one, two]) {
    assert.equal(sent.length, 1);
    assert.ok(sent[0].includes(LOCAL.address) && !sent[0].includes("203.0.113.10"));
  }
  assert.equal(state.matches.size, 0);
  assert.equal(state.allocations.running.size, 0);
  assert.ok(world.granted.includes(`grant-xp ${one.profile} 700`));
  const limited = Number(world.granted.find((line) => line.startsWith(`grant-xp ${two.profile}`)).split(" ")[2]);
  assert.ok(limited > 0 && limited <= 2000, "a worker cannot invent experience");
  assert.ok(!world.granted.some((line) => line.includes(idle.profile)));

  // Back online it first has to stay up; each further loss doubles the pause.
  world.alive = true;
  const back = await worker("ef".repeat(16));
  assert.equal(menu(idle.session), LOCAL);
  world.now += 61_000;
  await back.ping();
  assert.equal(menu(idle.session).worker, "na-east-1");
  assert.equal(hub.snapshot().workers[0].status, "ready");
});

test("a broken link alone does not end matches, a restart does", async (t) => {
  const { world, state, worker, player, match, settle, pass, menu, lost, hub } = await outage(t);
  const us = await worker();
  const one = player("One"), two = player("Two");
  const running = match([one, two]);
  us.socket.destroy();
  await settle(() => hub.status(hub.workers.get("na-east-1")) === "missing");
  await pass(20);
  assert.equal(menu(one.session), LOCAL);
  assert.equal(state.allocations.canLateJoin(state.allocations.running.get(running.id)), false);
  const again = await worker();
  assert.equal(again.welcome.resumed, true);
  assert.equal(lost().length, 0);
  assert.ok(state.allocations.running.has(running.id));
  assert.equal(menu(one.session).worker, "na-east-1");

  await worker("99".repeat(16));
  assert.equal(lost()[0].reason, "it restarted");
  assert.equal(state.allocations.running.size, 0);
  assert.equal(one.sent.length, 1);
  assert.equal(world.events.filter(({ event }) => event === "extension-return-failed").length, 0);
});

test("a stopped server hands over its players and may return at once", async (t) => {
  const { hub, worker, player, settle, menu, lost } = await outage(t);
  const us = await worker();
  const idle = player("Idle");
  us.send({ t: "quit" });
  await settle(() => lost().length === 1);
  assert.equal(idle.sent.length, 1);
  assert.equal(idle.session.menuWorker, undefined);
  await worker("ef".repeat(16));
  assert.equal(menu(idle.session).worker, "na-east-1");
  hub.drain("na-east-1", true);
  assert.equal(menu(idle.session), LOCAL);
  hub.drain("na-east-1", false);
  assert.equal(menu(idle.session).worker, "na-east-1");
});

test("a throttled server gets no new players but keeps its matches", async (t) => {
  const { world, state, worker, player, match, menu, lost } = await outage(t);
  const us = await worker();
  const one = player("One"), two = player("Two");
  match([one, two]);
  const report = async (fields, seconds) => { for (let i = 0; i < seconds; i++) { world.now += 1000; await us.ping(fields); } };
  await report({ measured: 2, strained: 2 }, 20);
  await report({ measured: 10, strained: 4 }, 20);
  await report({ measured: 10, strained: 8 }, 5);
  assert.equal(menu(one.session).worker, "na-east-1", "few players, a minority or a short dip do not count");
  await report({ measured: 10, strained: 8 }, 10);
  assert.equal(menu(one.session), LOCAL);
  assert.equal(state.allocations.running.size, 1);
  await report({ measured: 10, strained: 0 }, 301);
  assert.equal(menu(one.session).worker, "na-east-1");
  assert.equal(lost().length, 0);
});

test("players who cannot join a server are moved, and several of them take an empty server out of use", async (t) => {
  const { world, hub, worker, player, menu, lost } = await outage(t);
  const us = await worker();
  const blocked = player("Blocked");
  const pass = async (seconds) => { for (let i = 0; i < seconds && !lost().length; i++) { world.now += 1000; await us.ping({ players: 0 }); hub.tick(); } };
  await pass(22);
  assert.equal(blocked.sent.length, 1);
  assert.equal(menu(blocked.session), LOCAL);
  player("Second"); player("Third");
  await pass(22);
  assert.equal(lost()[0].reason, "players cannot join it");
});

test("blocked players do not evict a worker with active players, and stale watches do not disconnect it", async (t) => {
  const { worker, player, menu, lost, pass } = await outage(t);
  const us = await worker();
  const joined = player("Joined");
  await joined.admit(us, "menu");
  us.send({ t: "status", worlds: 1, players: 12 });
  await pass(1);
  const a = player("BlockedA"), b = player("BlockedB"), c = player("BlockedC");
  await pass(22);
  assert.equal(lost().length, 0);
  assert.equal(joined.sent.length, 0);
  assert.equal(menu(a.session), LOCAL);
  assert.equal(menu(b.session), LOCAL);
  assert.equal(menu(c.session), LOCAL);
  // A stale watch for an unknown player after a reconnect must be ignored, not kill the link.
  us.send({ t: "watch", id: 99, handle: "stale-session-handle" });
  await pass(1);
  assert.equal(lost().length, 0);
});

test("a worker only acts for players who were sent to it", async (t) => {
  const { world, worker, player, match } = await outage(t);
  const us = await worker();
  const one = player("One"), two = player("Two"), stranger = player("Stranger");
  const running = match([one, two]);
  await one.admit(us, `match-${running.id}`);
  for (const [to, line] of [["backend", `player ${stranger.profile} ${BUILD}`], ["backend", `grant-xp ${stranger.profile} 5`],
    ["proxy", `menu ${stranger.profile}`], ["proxy", `matchmaking-token ${stranger.gameSessionId}`], ["proxy", `match-joinable ${randomUUID()} 0`]])
    assert.match((await us.console(to, line)).error, /not on this server/u, line);
  world.now += 120_000;
  // The result arrives after the player has already reached the menu, and only once.
  assert.equal((await one.admit(us, "menu")).ok.profile, one.profile);
  const result = `match-complete ${one.profile} ${JSON.stringify({ xpGained: 1200, note: "two  spaces" })}`;
  assert.deepEqual((await us.console("backend", result)).ok, {});
  const saved = JSON.parse(world.granted.at(-1).slice(world.granted.at(-1).indexOf("{")));
  assert.deepEqual([saved.xpGained, saved.note], [1200, "two  spaces"]);
  assert.match((await us.console("backend", result)).error, /already recorded/u);
});

test("a match on this machine stays here when its first player's menu runs on an extension server", async (t) => {
  const { state, worker, player, match } = await outage(t);
  await worker();
  const first = player("First", { local: 60, "na-east-1": 50 }), second = player("Second", { local: 20, "na-east-1": 150 });
  assert.equal(first.session.menuWorker, "na-east-1");
  const running = match([first, second], true);
  assert.equal(running.extensionId, "local");
  for (const { gameSessionId } of [first, second]) assert.equal(state.matches.get(gameSessionId).endpoint.address, LOCAL.address);
});

test("an outdated worker is told the version to install, and the team hears of one that stays away", async (t) => {
  const { world, settings, worker, pass } = await outage(t);
  settings.extensions.requiredVersion = "v2";
  const { welcome: refused } = await worker("cd".repeat(16), "v1", "refused");
  assert.equal(refused.wantedVersion, "v2");
  await pass(300);
  assert.deepEqual(world.posts, [], "an update in progress is no problem");
  await worker("cd".repeat(16), "v1", "refused");
  await pass(301);
  assert.equal(world.posts.length, 1);
  assert.match(world.posts[0], /na-east-1.*runs version v1 instead of v2/u);
  await worker("ef".repeat(16), "v2");
  assert.equal(world.posts.length, 2);
  await pass(5);
  assert.equal(world.posts.length, 2);
});

test("workers send the scoreboards and sessions of their own players while the panel asks for them", async (t) => {
  const { world, hub, worker, player, match } = await outage(t);
  const us = await worker();
  assert.equal((await us.ping()).watched, false);
  const one = player("One"), two = player("Two");
  const running = match([one, two]);
  assert.deepEqual(hub.scoreboards(), []);
  assert.equal((await us.ping()).watched, true);
  await us.ping({ scoreboards: [{ match: running.id, players: [] }, { match: "another", players: [] }, null] });
  assert.deepEqual(hub.scoreboards().map((board) => board.match), [running.id]);
  await one.admit(us, `match-${running.id}`);
  await us.ping({ sessions: [one, two].map(({ profile }) => ({ player: { profile }, world: "match" })) });
  assert.deepEqual(hub.sessions(), [{ profile: one.profile, world: "match", server: "NA-East" }]);
  world.now += 6000;
  assert.equal((await us.ping()).watched, false);
});

test("a Discord alert is sent again when Discord does not take it", async (t) => {
  const bodies = [], failures = [];
  let delivered;
  const done = new Promise((resolve) => { delivered = resolve; });
  const server = require("node:http").createServer((request, response) => {
    let body = "";
    request.on("data", (data) => { body += data; });
    request.on("end", () => {
      bodies.push(JSON.parse(body));
      response.writeHead(bodies.length === 1 ? 500 : 204).end();
      if (bodies.length === 2) delivered();
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  let now = 0;
  const post = discordPost(`http://127.0.0.1:${server.address().port}/`, (event, detail) => failures.push(detail), 5);
  const alerts = new ExtensionAlerts({ post, clock: () => now });
  alerts.away("us", "it does not answer");
  alerts.tick();
  assert.equal(bodies.length, 0, "a restart takes a moment");
  now = 600_000;
  alerts.tick();
  await done;
  assert.match(bodies[1].content, /us.*does not answer/u);
  assert.deepEqual(failures, [{ status: 500 }]);
});

test("XD_EXTENSIONS_MAX_PLAYERS routes new players and lobbies elsewhere once a worker reaches its cap", async (t) => {
  const { hub, worker } = await outage(t);
  hub.ext = { ...hub.ext, maxPlayers: 75 };
  const us = await worker();
  const naSession = { claims: { appBuildId: BUILD, pings: { local: 120, "na-east-1": 25 } } };
  const twoNa = [
    { authentication: "a", pings: { local: 120, "na-east-1": 25 }, region: "NA-East" },
    { authentication: "b", pings: { local: 120, "na-east-1": 25 }, region: "NA-East" },
  ];

  // Under cap (74): single player fits on US, 2-player lobby would exceed 75 so it falls back to local.
  await us.ping({ players: 74 });
  assert.equal(hub.endpointForPlayer(naSession, LOCAL).worker, "na-east-1");
  assert.equal(hub.chooseForLobby(twoNa, BUILD, LOCAL).id, "local");

  // At cap (75): both single players and lobbies fall back to local.
  await us.ping({ players: 75 });
  assert.equal(hub.endpointForPlayer(naSession, LOCAL), LOCAL);
  assert.equal(hub.chooseForLobby(twoNa, BUILD, LOCAL).id, "local");

  // Live override raises cap to 100 (or 0 = unlimited) without restart.
  assert.deepEqual(hub.setMaxPlayers("na-east-1", 100), { id: "na-east-1", maxPlayers: 100 });
  assert.equal(hub.snapshot().workers[0].maxPlayers, 100);
  assert.equal(hub.endpointForPlayer(naSession, LOCAL).worker, "na-east-1");
  assert.equal(hub.chooseForLobby(twoNa, BUILD, LOCAL).id, "na-east-1");
});

test("a playlist chosen in the Play menu stays in its region; Quick Play searches every region, its own first", async (t) => {
  const { state, playlists, unranked, join, worker, player } = await outage(t);
  await worker();
  const { matchmaking, allocations, matches } = state;
  const tdm = [playlists.forBuild(BUILD).find((playlist) => playlist.key === "tdm")];
  const eu = { local: 20, "na-east-1": 110 };
  const search = ({ token, session }, lists) => join(token, session, lists);
  const lobbyOf = ({ gameSessionId }) => matchmaking.lobbies.get(matchmaking.members.get(gameSessionId)?.lobby);
  const start = (lobby) => {
    matchmaking.startVoting(lobby.id);
    matchmaking.finishVoting(lobby.id, 0);
    return allocations.start(lobby.id, true);
  };

  // A match running in US East takes no EU player who chose its playlist, but takes EU's Quick Play.
  const us = player("Us");
  search(us, tdm);
  const running = start(lobbyOf(us));
  assert.equal(running.region, "NA-East");
  const chooser = player("Chooser", eu), quick = player("Quick", eu);
  search(chooser, tdm);
  assert.equal(lobbyOf(chooser).region, "EU");
  // The lobby of the player's own region comes before the running match of another.
  search(quick, unranked());
  assert.equal(matches.has(quick.gameSessionId), false);
  assert.ok(lobbyOf(quick));
  matchmaking.cancel(lobbyOf(chooser).id);
  if (lobbyOf(quick)) matchmaking.cancel(lobbyOf(quick).id);
  search(quick, unranked());
  assert.equal(matches.get(quick.gameSessionId).match.id, running.id);
  matches.clear();
  allocations.running.clear();

  // A lobby of Quick Play searches moves to the region of the first player who stays in one, whatever the others' pings.
  const first = player("First", eu), second = player("Second", eu), third = player("Third");
  search(first, unranked());
  search(second, unranked());
  const lobby = lobbyOf(first);
  assert.equal(lobbyOf(second), lobby);
  const allowed = playlists.forBuild(BUILD).filter((playlist) => playlist.id === lobby.playlist.id);
  search(third, allowed);
  assert.equal(lobbyOf(third), lobby);
  assert.equal(lobby.region, "NA-East");
  const late = player("Late", eu);
  search(late, allowed);
  assert.notEqual(lobbyOf(late), lobby, "the lobby has settled in US East");
  assert.equal(start(lobby).extensionId, "na-east-1");
});
