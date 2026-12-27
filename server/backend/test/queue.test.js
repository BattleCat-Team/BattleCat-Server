import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import assert from "node:assert/strict";
import { createQueueService } from "../src/queue.js";
import { createAuthService } from "../src/auth/service.js";
import { handleAuthRequest } from "../src/auth/routes.js";
import tickets from "../src/auth/tickets.cjs";

test("MaxPlayers=-1 (unlimited) admits everyone immediately without queueing", () => {
  const q = createQueueService({ maxPlayers: -1 });
  assert.deepEqual(q.admit("u1"), { allowed: true });
  assert.equal(q.join("u2").status, "ready");
});

test("MaxPlayers=0 (maintenance mode) blocks all regular players even when empty, while allowing bypass staff", () => {
  const q = createQueueService({ maxPlayers: 0 });
  assert.equal(q.admit("regular").allowed, false);
  assert.equal(q.join("regular").status, "queued");
  assert.equal(q.admit("owner", { bypass: true }).allowed, true);
  // Lifting limit live to -1 immediately promotes queued players.
  q.setLimit(-1);
  assert.equal(q.status("regular").status, "ready");
  assert.equal(q.admit("regular").allowed, true);
});

test("enforces MaxPlayers server-side, maintains FIFO order, promotes on leave, and evicts stale pollers", () => {
  let clock = 1_000_000;
  const active = new Set();
  const q = createQueueService({ maxPlayers: 2, activeProfiles: () => active, now: () => clock });

  // First two players are admitted immediately (reserved slots).
  assert.equal(q.admit("p1").allowed, true);
  assert.equal(q.admit("p2").allowed, true);
  // Third player cannot bypass bootstrap-ticket while full.
  const denied = q.admit("p3");
  assert.equal(denied.allowed, false);
  assert.equal(denied.active, 2);
  assert.equal(denied.maxPlayers, 2);

  // p3 and p4 join the FIFO queue.
  const s3 = q.join("p3");
  assert.equal(s3.status, "queued");
  assert.equal(s3.position, 1);
  assert.equal(s3.queueLength, 1);

  const s4 = q.join("p4");
  assert.equal(s4.status, "queued");
  assert.equal(s4.position, 2);
  assert.equal(s4.queueLength, 2);

  // When p1 leaves, p3 is automatically promoted to ready while p4 moves to #1.
  q.leave("p1");
  assert.equal(q.status("p3").status, "ready");
  assert.equal(q.admit("p3").allowed, true);
  const s4After = q.status("p4");
  assert.equal(s4After.status, "queued");
  assert.equal(s4After.position, 1);

  // Stale poller (>20s without polling) is evicted automatically.
  clock += 25_000;
  assert.equal(q.status("p4").status, "none");

  // Raising limit live promotes queued players immediately.
  q.join("p5");
  assert.equal(q.status("p5").status, "queued");
  q.setLimit(3);
  assert.equal(q.status("p5").status, "ready");
});

test("server-verified bypass admits staff immediately even when full and queue is non-empty", () => {
  const q = createQueueService({ maxPlayers: 1 });
  assert.equal(q.admit("p1").allowed, true);
  assert.equal(q.admit("p2").allowed, false);
  assert.equal(q.join("p2").status, "queued");

  // Owner with server-verified Discord role bypasses the queue immediately.
  assert.equal(q.admit("owner", { bypass: true }).allowed, true);
  // Regular queued player p2 stays queued and cannot slip through.
  assert.equal(q.admit("p2").allowed, false);
  assert.equal(q.status("p2").status, "queued");
});

test("P2P bootstrap-ticket skips Dedicated queue, respects Maintenance Mode (0), and stamps signed p2p claim", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bc-p2p-queue-"));
  const auth = createAuthService({ directory: dir, mode: "open", ipRateLimit: false });
  try {
    const p1 = auth.connect("PlayerOne");
    const p2 = auth.connect("PlayerTwo");
    const queue = createQueueService({ maxPlayers: 1 });
    const hosting = { dedicated: true, p2p: true };
    const call = (token, payload) => handleAuthRequest({
      method: "POST",
      pathname: "/revival/v1/auth/bootstrap-ticket",
      headers: { "content-type": "application/json", authorization: `Bearer ${token}` },
      body: Buffer.from(JSON.stringify(payload)),
      address: "127.0.0.1",
      auth,
      queue,
      hosting,
    });

    // Dedicated slot 1/1 taken by PlayerOne.
    const res1 = await call(p1.accessToken, {});
    assert.equal(res1.status, 200);
    const claims1 = tickets.verifyTicket(auth.gameSession(res1.body.ticket, "main_1963").ticket, auth.publicKey, "revival-game");
    assert.equal(claims1.p2p, undefined);

    // PlayerTwo is blocked on Dedicated while full.
    await assert.rejects(() => call(p2.accessToken, {}), { code: "server_full" });

    // PlayerTwo skips the Dedicated queue with { p2p: true } and does NOT consume a Dedicated slot.
    const res2 = await call(p2.accessToken, { p2p: true });
    assert.equal(res2.status, 200);
    assert.equal(queue.stats().active, 1);
    const claims2 = tickets.verifyTicket(auth.gameSession(res2.body.ticket, "main_1963").ticket, auth.publicKey, "revival-game");
    assert.equal(claims2.p2p, true);

    // Maintenance Mode (MaxPlayers = 0) still blocks P2P!
    queue.setLimit(0);
    await assert.rejects(() => call(p2.accessToken, { p2p: true }), { code: "server_full" });

    // Disabling P2P rejects { p2p: true }.
    queue.setLimit(10);
    hosting.p2p = false;
    await assert.rejects(() => call(p2.accessToken, { p2p: true }), { code: "p2p_disabled" });
  } finally {
    await auth.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("Maintenance Mode (0) blocks players with prior active sessions or reservations unless bypass is true", () => {
  const active = new Set(["prior-player"]);
  const q = createQueueService({ maxPlayers: 10, activeProfiles: () => active });

  // Before maintenance: prior-player and reserved-player are admitted.
  assert.equal(q.admit("prior-player").allowed, true);
  assert.equal(q.admit("reserved-player").allowed, true);

  // Switching to Maintenance Mode clears prior reservations and ignores activeGameProfiles.
  q.setLimit(0);
  assert.equal(q.admit("prior-player").allowed, false);
  assert.equal(q.admit("reserved-player").allowed, false);
  assert.equal(q.join("prior-player").status, "queued");
  assert.equal(q.status("prior-player").status, "queued");

  // Explicit staff bypass still works and grants a follow-up reservation for game-ticket refresh.
  assert.equal(q.admit("staff-user", { bypass: true }).allowed, true);
  assert.equal(q.admit("staff-user").allowed, true);
});

test("a player holds a slot until their game goes quiet or their session ends", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-count-"));
  let time = 1_800_000_000;
  const auth = createAuthService({ directory: dir, mode: "open", now: () => time });
  const q = createQueueService({ maxPlayers: 10, activeProfiles: () => auth.activeGameProfiles() });
  try {
    const [first, second] = ["First", "Second"].map(name => auth.connect(name, "test"));
    for (const login of [first, second]) auth.checkGameSession(login.sessionId, login.user.id, "main_1963");
    assert.equal(q.stats().active, 2);

    auth.logout(first.accessToken);
    auth.pruneGamePresence();
    assert.deepEqual([...auth.activeGameProfiles()], [second.user.id]);

    time += 90;
    assert.equal(q.stats().active, 0);
  } finally {
    await auth.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
