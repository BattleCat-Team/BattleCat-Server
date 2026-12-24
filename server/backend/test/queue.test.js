import test from "node:test";
import assert from "node:assert/strict";
import { createQueueService } from "../src/queue.js";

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
