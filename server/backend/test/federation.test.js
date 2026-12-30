import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createAuthService } from "../src/auth/service.js";
import { createAntiExploit } from "../src/federation/anti-exploit.js";
import { createFederationClient } from "../src/federation/client.js";
import { createFederationRouter, extractPlaylistIni } from "../src/federation/routes.js";
import { createFederationStore } from "../src/federation/store.js";
import { createRequestHandler } from "../src/router.js";
import { createQuestSource } from "../src/quest-files.js";

test("anti-exploit blocks replay attacks and clamps excessive or short-match XP", async () => {
  let clock = 1_000_000;
  const guard = createAntiExploit({
    limits: { maxXpPerMinute: 1000, maxMatchXp: 10_000, maxWeaponXpPerMatch: 5000, maxHourlyXp: 12_000, minMatchSeconds: 30 },
    now: () => clock,
  });

  await guard.issueMatchNonce({ nodeId: "n1", matchId: "m1", botRatio: 0 });
  clock += 300_000; // 5 minutes later

  // Legitimate match: 5 minutes, 4000 XP
  const ok = await guard.validateMatchReport({
    nodeId: "n1", profileId: "p1", matchId: "m1",
    payload: { playtimeSeconds: 300, xpGained: 4000, weaponXp: { W1: 2000 }, characterXp: { C1: 4000 } },
  });
  assert.equal(ok.rejected, false);
  assert.equal(ok.anomalies.length, 0);
  assert.equal(ok.payload.xpGained, 4000);

  // Replaying the same match for the same player is rejected.
  const replay = await guard.validateMatchReport({
    nodeId: "n1", profileId: "p1", matchId: "m1",
    payload: { playtimeSeconds: 300, xpGained: 4000, weaponXp: {}, characterXp: {} },
  });
  assert.equal(replay.rejected, true);
  assert.equal(replay.reason, "duplicate_match_report");

  // Short match (< 30s) yields 0 XP and flags an anomaly.
  await guard.issueMatchNonce({ nodeId: "n1", matchId: "m2", botRatio: 0 });
  clock += 10_000;
  const shortMatch = await guard.validateMatchReport({
    nodeId: "n1", profileId: "p1", matchId: "m2",
    payload: { playtimeSeconds: 10, xpGained: 2500, weaponXp: { W1: 900 }, characterXp: {} },
  });
  assert.equal(shortMatch.rejected, false);
  assert.equal(shortMatch.payload.xpGained, 0);
  assert.equal(shortMatch.payload.weaponXp.W1, 0);
  assert.ok(shortMatch.anomalies.some((a) => a.startsWith("short_match_xp")));

  // All-bot match clamps XP down to bot ceiling (~35% of max).
  await guard.issueMatchNonce({ nodeId: "n1", matchId: "m3", botRatio: 1.0 });
  clock += 600_000; // 10 minutes
  const botFarm = await guard.validateMatchReport({
    nodeId: "n1", profileId: "p1", matchId: "m3",
    payload: { playtimeSeconds: 600, xpGained: 99_999, weaponXp: { W1: 50_000 }, characterXp: {} },
  });
  assert.equal(botFarm.rejected, false);
  assert.ok(botFarm.payload.xpGained <= 3500, `expected bot-clamped XP <= 3500, got ${botFarm.payload.xpGained}`);
  assert.ok(botFarm.payload.weaponXp.W1 <= 1750);
  assert.ok(botFarm.anomalies.length >= 2);
});

test("federation store creates, authenticates, revokes, restores, and auto-quarantines nodes", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-fed-"));
  const store = await createFederationStore({
    directory: dir,
    federation: { role: "central", mongoUrl: "", redisUrl: "", mongoDatabase: "battlecat" },
  });
  // Close the database before removing its directory; on Windows the WAL -shm mapping lingers a
  // moment after close, so retry the removal until the OS releases it (otherwise EPERM).
  t.after(async () => {
    await store.close();
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  });

  const created = store.createNode("EU-Frankfurt-1");
  assert.ok(created.key.startsWith("bc_node_"));
  assert.equal(created.status, "active");

  const authed = await store.authenticateNode(created.key);
  assert.equal(authed.authorized, true);
  assert.equal(authed.id, created.id);

  // Revocation takes effect immediately.
  store.revokeNode(created.id);
  const revoked = await store.authenticateNode(created.key);
  assert.equal(revoked.authorized, false);
  assert.equal(revoked.status, "revoked");

  store.restoreNode(created.id);
  assert.equal((await store.authenticateNode(created.key)).authorized, true);

  // 5 anomalies within an hour auto-quarantines the node.
  for (let i = 0; i < 4; i += 1) {
    assert.equal(store.recordAnomaly(created.id, "p1", "xp_clamped").quarantined, false);
  }
  assert.equal(store.recordAnomaly(created.id, "p1", "xp_clamped").quarantined, true);
  assert.equal((await store.authenticateNode(created.key)).authorized, false);
  assert.equal(store.auditAnomalies(created.id).length, 5);
});

test("federation supports permissions, SSO handoff, central/local bans, friends, playlists, version soft-block, and anticheat", async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-fed-e2e-"));
  const centralDir = path.join(root, "central");
  const nodeDir = path.join(root, "node");
  const centralIni = path.join(root, "server.ini");
  fs.writeFileSync(centralIni, `[Server]\nName=Central\n\n[Playlist season3.featured-tdm]\nid=11111111111111111111111111111111\nname=Featured TDM\nenabled=true\nmodes=tdm\nmaps=arena\nscreen=3\nminimumplayers=2\nmaximumplayers=12\n`, "utf8");

  const centralStore = await createFederationStore({
    directory: centralDir,
    federation: { role: "central", mongoUrl: "", redisUrl: "", mongoDatabase: "battlecat" },
  });
  const centralAuth = createAuthService({ directory: centralDir, mode: "accounts", allowedBuilds: "all" });
  const antiExploit = createAntiExploit();

  const centralConfig = {
    serverName: "BattleCat Official",
    allowedBuilds: centralAuth.activeBuilds(),
    unlocks: ["WeaponSkins"],
    unreleasedStoreItems: false,
    botXpMultiplier: 0.25,
    bots: "random",
    antiCheat: { hitChecks: "block" },
    serverIniPath: centralIni,
    maxBodyBytes: 1_048_576,
    responseLatencyMs: 0,
    discoveryMode: false,
    federation: {
      role: "central",
      enforceVersion: true,
      requiredVersion: "abc1234",
      antiExploit: antiExploit.limits,
    },
  };
  const logger = { info() {}, warn() {}, error() {} };
  const centralHandler = createRequestHandler({
    config: centralConfig,
    logger,
    auth: centralAuth,
    federationStore: centralStore,
    antiExploit,
  });
  const centralHttp = http.createServer(centralHandler);
  await new Promise((resolve) => centralHttp.listen(0, "127.0.0.1", resolve));
  const centralUrl = `http://127.0.0.1:${centralHttp.address().port}`;
  let nodeAuth = null;
  const clients = [];
  t.after(async () => {
    for (const c of clients) c.close();
    centralHttp.closeAllConnections?.();
    await new Promise((resolve) => centralHttp.close(resolve));
    if (nodeAuth) await nodeAuth.close();
    await centralAuth.close();
    await centralStore.close();
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  });

  // Create two Central players + make them friends.
  await centralAuth.register("Alice", "Password123!");
  await centralAuth.register("Bob", "Password123!");
  const aliceLogin = await centralAuth.login("Alice", "Password123!");
  const bobLogin = await centralAuth.login("Bob", "Password123!");
  assert.equal(centralAuth.changeFriendship(aliceLogin.user.id, bobLogin.user.id, "send"), null);
  assert.equal(centralAuth.changeFriendship(bobLogin.user.id, aliceLogin.user.id, "accept"), null);

  // Create a node key on Central with all sync permissions allowed.
  const created = centralStore.createNode("EU-Community", {
    allowProgression: true,
    allowPlaylists: true,
    allowFriends: true,
  });

  // 1) Outdated community node gets soft-blocked from progression sync while playlists/friends stay active.
  const outdatedClient = createFederationClient({
    centralUrl,
    nodeKey: created.key,
    version: "old0000",
    hitChecks: "block",
    requestedSync: { progression: true, playlists: true, friends: true },
    logger,
  });
  clients.push(outdatedClient);
  const hbOutdated = await outdatedClient.heartbeat(1);
  assert.equal(hbOutdated.outdated, true);
  assert.equal(hbOutdated.effectiveSync.progression, false);
  assert.equal(hbOutdated.effectiveSync.playlists, true);
  assert.equal(hbOutdated.effectiveSync.friends, true);
  await assert.rejects(() => outdatedClient.fetchPlayerSnapshot(aliceLogin.user.id, centralAuth.activeBuilds()[0]), (err) => err.status === 409);

  // 2) Up-to-date node gets full effectiveSync + canonical progressionPolicy.
  const nodeClient = createFederationClient({
    centralUrl,
    nodeKey: created.key,
    version: "abc1234",
    hitChecks: "block",
    requestedSync: { progression: true, playlists: true, friends: true },
    logger,
  });
  clients.push(nodeClient);
  const hbOk = await nodeClient.heartbeat(2);
  assert.equal(hbOk.outdated, false);
  assert.equal(hbOk.effectiveSync.progression, true);
  assert.deepEqual(hbOk.progressionPolicy.unlocks, ["WeaponSkins"]);
  assert.equal(hbOk.progressionPolicy.botXpMultiplier, 0.25);

  // The node's players get Central's quests, also when the node's own file differs, and Central counts them.
  const nodeQuests = createQuestSource(nodeClient, logger);
  const central = await (await fetch(`${centralUrl}/revival/v1/server`)).json();
  assert.ok(hbOk.progressionPolicy.quests.length > 0);
  assert.deepEqual(nodeQuests().info, central.questFiles);
  const snapshot = await nodeClient.fetchPlayerSnapshot(aliceLogin.user.id, centralAuth.activeBuilds()[0]);
  assert.deepEqual(snapshot.progression.quests, hbOk.progressionPolicy.quests.map(({ id, statUid, threshold }) => ({ id, statUid, threshold })));
  const policy = nodeClient.state.progressionPolicy;
  nodeClient.state.progressionPolicy = { ...policy, quests: [{ ...policy.quests[0], goal: "Changed on Central" }] };
  assert.notEqual(nodeQuests().info.sha256, central.questFiles.sha256);
  nodeClient.state.progressionPolicy = { ...policy, quests: [{ ...policy.quests[0], skin: "unknown" }] };
  assert.equal(nodeQuests(), null, "quests the node cannot show are left out");
  nodeClient.state.progressionPolicy = { ...policy, quests: [] };
  assert.equal(nodeQuests(), null, "Central has turned them off");

  // 3) Central permission update revokes progression without revoking key.
  centralStore.updateNodePermissions(created.id, { allowProgression: false });
  const hbRevokedProg = await nodeClient.heartbeat(2);
  assert.equal(hbRevokedProg.effectiveSync.progression, false);
  assert.deepEqual(nodeQuests().info, createQuestSource(null)().info, "without the sync the node has its own quests");
  centralStore.updateNodePermissions(created.id, { allowProgression: true });
  await nodeClient.heartbeat(2);

  // 4) SSO handoff from Central -> community node (Mode=discord without local ClientSecret).
  nodeAuth = createAuthService({
    directory: nodeDir,
    mode: "discord",
    allowedBuilds: "all",
    federationClient: nodeClient,
  });
  const handoffRes = await fetch(`${centralUrl}/revival/v1/auth/federation-handoff`, {
    method: "POST",
    headers: { authorization: `Bearer ${aliceLogin.accessToken}`, "content-type": "application/json" },
    body: "{}",
  });
  assert.equal(handoffRes.status, 200);
  const { handoffCode } = await handoffRes.json();
  const ssoSession = await nodeAuth.discordSso(handoffCode);
  assert.equal(ssoSession.user.id, aliceLogin.user.id);
  assert.equal(ssoSession.user.username, "Alice");
  // Single-use handoff cannot be replayed.
  await assert.rejects(() => nodeAuth.discordSso(handoffCode));

  // 5) Central bans follow Central and do not overwrite node-local bans.
  centralAuth.setAccountBanned(aliceLogin.user.id, true);
  const { banned } = await nodeClient.fetchBans();
  assert.ok(banned.includes(aliceLogin.user.id));
  nodeAuth.syncCentralBans(banned);
  assert.throws(() => nodeAuth.session(ssoSession.accessToken));
  // Unban on Central restores access unless locally banned.
  centralAuth.setAccountBanned(aliceLogin.user.id, false);
  nodeAuth.syncCentralBans((await nodeClient.fetchBans()).banned);
  // Local community ban still blocks Alice on this node only.
  nodeAuth.setAccountBanned(aliceLogin.user.id, true);
  const handoff2 = await centralStore.createSsoHandoff(aliceLogin.user.id);
  await assert.rejects(() => nodeAuth.discordSso(handoff2.handoffCode), /banned on this server/i);
  // Central itself is unaffected by node's local ban (Alice can sign in on Central again).
  const aliceRelogin = await centralAuth.login("Alice", "Password123!");
  assert.equal(centralAuth.session(aliceRelogin.accessToken).user.username, "Alice");

  // 6) Friends sync from Central.
  const friends = await nodeClient.fetchFriends(aliceLogin.user.id);
  assert.equal(friends.relationships.length, 1);
  assert.equal(friends.relationships[0].username, "Bob");

  // 7) Playlist extraction & sync.
  const pl = await nodeClient.fetchPlaylists();
  assert.ok(pl.text.includes("[Playlist season3.featured-tdm]"));
  assert.equal(pl.revision, extractPlaylistIni(centralIni).revision);

  // 8) Anti-cheat reporting to Central.
  await nodeClient.reportAntiCheat({
    profileId: bobLogin.user.id,
    username: "Bob",
    matchId: "m-99",
    shotsOverCadence: 4,
    implausibleMoves: 2,
    rejectedHits: { wall: 3 },
  });
  const reports = centralStore.listAntiCheatReports(bobLogin.user.id);
  assert.equal(reports.length, 1);
  assert.equal(reports[0].nodeName, "EU-Community");
  assert.equal(reports[0].shotsOverCadence, 4);
  assert.deepEqual(reports[0].rejectedHits, { wall: 3 });
});
