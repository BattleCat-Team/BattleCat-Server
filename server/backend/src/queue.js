// Server-enforced player cap and FIFO waiting queue.
// Players cannot obtain a bootstrap-ticket while full unless they hold a backend reservation.

const POLL_TIMEOUT_MS = 20_000;
const RESERVATION_MS = 90_000;
const MAX_QUEUE_ENTRIES = 4096;

export function createQueueService({
  maxPlayers = -1,
  activeProfiles = () => new Set(),
  now = Date.now,
} = {}) {
  const initial = Math.trunc(Number(maxPlayers));
  let limit = Number.isFinite(initial) ? Math.max(-1, initial) : -1;
  const queue = new Map();        // userId -> { joinedAt, lastSeen }
  const reservations = new Map(); // userId -> expiresAt

  function prune() {
    const time = now();
    for (const [userId, until] of reservations) {
      if (until <= time) reservations.delete(userId);
    }
    for (const [userId, entry] of queue) {
      if (time - entry.lastSeen > POLL_TIMEOUT_MS) queue.delete(userId);
    }
  }

  function occupied() {
    const active = activeProfiles();
    let count = active.size;
    for (const userId of reservations.keys()) {
      if (!active.has(userId)) count += 1;
    }
    return { active, count };
  }

  function promote() {
    prune();
    if (limit < 0) {
      const time = now();
      for (const userId of queue.keys()) {
        reservations.set(userId, time + RESERVATION_MS);
      }
      queue.clear();
      return;
    }
    let { active, count } = occupied();
    const time = now();
    for (const userId of [...queue.keys()]) {
      if ((limit !== 0 && active.has(userId)) || reservations.has(userId)) {
        queue.delete(userId);
        continue;
      }
      if (count >= limit) break;
      queue.delete(userId);
      reservations.set(userId, time + RESERVATION_MS);
      count += 1;
    }
  }

  function snapshot(userId) {
    promote();
    const { active, count } = occupied();
    if (limit < 0 || (limit !== 0 && active.has(userId)) || reservations.has(userId)) {
      return { status: "ready", position: 0, queueLength: queue.size, active: count, maxPlayers: Math.max(0, limit), pollMs: 3000 };
    }
    let position = 0;
    for (const id of queue.keys()) {
      position += 1;
      if (id === userId) {
        return { status: "queued", position, queueLength: queue.size, active: count, maxPlayers: limit, pollMs: 3000 };
      }
    }
    return { status: "none", position: 0, queueLength: queue.size, active: count, maxPlayers: limit, pollMs: 3000 };
  }

  return Object.freeze({
    get limit() { return limit; },
    setLimit(next) {
      const raw = typeof next === "string" ? next.trim().toLowerCase() : next;
      const parsed = raw === "unlimited" || raw === "off" ? -1 : Number(raw);
      if (!Number.isSafeInteger(parsed) || parsed < -1 || parsed > 10000) {
        throw new Error("MaxPlayers must be -1 (unlimited), 0 (maintenance), or 1 to 10000");
      }
      limit = parsed;
      if (limit === 0) reservations.clear();
      promote();
      return this.stats();
    },
    stats() {
      promote();
      const { count } = occupied();
      return { active: count, maxPlayers: limit, queueLength: queue.size };
    },
    /// Called by POST /revival/v1/auth/bootstrap-ticket. Enforces MaxPlayers server-side.
    admit(userId, { bypass = false } = {}) {
      promote();
      if (limit < 0) return { allowed: true };
      if (bypass) {
        reservations.set(userId, now() + RESERVATION_MS);
        queue.delete(userId);
        return { allowed: true };
      }
      const { active, count } = occupied();
      if ((limit !== 0 && active.has(userId)) || reservations.has(userId)) {
        reservations.set(userId, now() + RESERVATION_MS);
        queue.delete(userId);
        return { allowed: true };
      }
      if (count < limit && queue.size === 0) {
        reservations.set(userId, now() + RESERVATION_MS);
        return { allowed: true };
      }
      return { allowed: false, active: count, maxPlayers: limit, queueLength: queue.size };
    },
    join(userId) {
      promote();
      const { active, count } = occupied();
      const time = now();
      if (limit < 0 || (limit !== 0 && active.has(userId)) || reservations.has(userId)) {
        if (limit >= 0) reservations.set(userId, time + RESERVATION_MS);
        queue.delete(userId);
        return snapshot(userId);
      }
      if (count < limit && queue.size === 0) {
        reservations.set(userId, time + RESERVATION_MS);
        return snapshot(userId);
      }
      if (!queue.has(userId)) {
        if (queue.size >= MAX_QUEUE_ENTRIES) {
          return { status: "full", position: 0, queueLength: queue.size, active: count, maxPlayers: limit, pollMs: 5000 };
        }
        queue.set(userId, { joinedAt: time, lastSeen: time });
      } else {
        queue.get(userId).lastSeen = time;
      }
      return snapshot(userId);
    },
    status(userId) {
      promote();
      const entry = queue.get(userId);
      if (entry) entry.lastSeen = now();
      return snapshot(userId);
    },
    leave(userId) {
      queue.delete(userId);
      reservations.delete(userId);
      promote();
      return { left: true };
    },
  });
}
