"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const tls = require("node:tls");
const { test } = require("node:test");
const { randomUUID } = require("node:crypto");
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

test("ExtensionHub authenticates workers, routes closest VPS, and supports region-first matchmaking with spillover", async (t) => {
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
      spilloverMs: 20_000,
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

  // 5) Region-aware matchmaking: prefers same region before spillover, spills over after spilloverMs,
  // and MatchAllocations hosts the match on the optimal extension VPS.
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

  // Player B (EU) searches immediately (before 20s spillover) -> gets own EU lobby instead of high-ping NA lobby.
  const pB = mkPlayer("EU1", { local: 19, "na-east-1": 108 });
  matchmaking.join(pB.channel, pB.auth, search, pB.tok);
  assert.equal(matchmaking.lobbies.size, 2);

  // Advance clock past spilloverMs (25s), remove EU lobby, and another EU player spills over into waiting NA lobby.
  matchmaking.leave(pB.channel);
  assert.equal(matchmaking.lobbies.size, 1);
  now += 25_000;
  const pC = mkPlayer("EU2", { local: 21, "na-east-1": 102 });
  matchmaking.join(pC.channel, pC.auth, search, pC.tok);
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
});
