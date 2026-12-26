import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createAntiExploit } from "../src/federation/anti-exploit.js";
import { createFederationStore } from "../src/federation/store.js";
import { createFederationRouter } from "../src/federation/routes.js";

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

test("federation router tracks regional heartbeats, whitelists proxy verbs, and auto-issues match nonces on admit", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-fed-router-"));
  const store = await createFederationStore({
    directory: dir,
    federation: { role: "central", mongoUrl: "", redisUrl: "", mongoDatabase: "battlecat" },
  });
  t.after(async () => {
    await store.close();
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  });

  const guard = createAntiExploit();
  const created = store.createNode("US-East-1", { region: "US-East" });
  const asked = [];
  const router = createFederationRouter({
    config: { federation: { role: "central" } },
    auth: null,
    federationStore: store,
    antiExploit: guard,
    askProxy: async (line) => {
      asked.push(line);
      if (line.startsWith("admit ")) {
        return { sessionId: "s1", gameSessionId: "g1", name: "Tester", profile: "p1", purpose: "match-m42", match: { id: "m42" }, matchmakingToken: "tok" };
      }
      return { ok: true };
    },
  });

  const headers = { authorization: `NodeKey ${created.key}` };
  const hb = await router({
    method: "POST",
    url: new URL("https://central/revival/v1/federation/heartbeat"),
    headers,
    body: Buffer.from(JSON.stringify({ publicAddress: "198.51.100.10", region: "US-East", gamePorts: { main_1963: 20003 }, players: 12 })),
  });
  assert.equal(hb.status, 200);

  const nodes = await router({ method: "GET", url: new URL("https://central/revival/v1/federation/nodes"), headers, body: Buffer.alloc(0) });
  assert.equal(nodes.status, 200);
  assert.equal(nodes.body.nodes.length, 1);
  assert.equal(nodes.body.nodes[0].region, "US-East");
  assert.equal(nodes.body.nodes[0].gamePorts.main_1963, 20003);

  // Forbidden admin verb is blocked.
  const denied = await router({
    method: "POST",
    url: new URL("https://central/revival/v1/federation/proxy/ask"),
    headers,
    body: Buffer.from(JSON.stringify({ line: "matchmaking-lock true" })),
  });
  assert.equal(denied.status, 403);

  // Allowed gameserver admit succeeds and automatically registers the match nonce.
  const admitted = await router({
    method: "POST",
    url: new URL("https://central/revival/v1/federation/proxy/ask"),
    headers,
    body: Buffer.from(JSON.stringify({ line: "admit auth1 ticket1 main_1963" })),
  });
  assert.equal(admitted.status, 200);
  assert.equal(admitted.body.result.purpose, "match-m42");
  assert.equal(asked.length, 1);

  const consumed = await guard.consumeMatchNonce({ nodeId: created.id, matchId: "m42", profileId: "p1" });
  assert.equal(consumed.ok, true);
});
