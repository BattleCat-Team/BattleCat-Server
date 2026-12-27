// Central federation storage: revocable node key registry, permissions, anomaly & anti-cheat
// auditing, single-use SSO handoffs, optional Redis cache, and optional MongoDB progression sync.
import { createHash, randomBytes, randomUUID } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";

const KEY_PREFIX = "bc_node_";
const HANDOFF_PREFIX = "bc_sso_";
const QUARANTINE_THRESHOLD_PER_HOUR = 5;
const HEARTBEAT_TTL_SECONDS = 90;
const SSO_TTL_SECONDS = 60;
const MAX_LOCAL_HANDOFFS = 4096;

function hashKey(rawKey) {
  return createHash("sha256").update(String(rawKey)).digest("hex");
}

async function connectRedis(redisUrl, logger) {
  if (!redisUrl) return null;
  let redisPkg;
  try {
    redisPkg = await import("redis");
  } catch {
    throw new Error("RedisURL is set, but the 'redis' npm package is not installed. Run 'npm install' in server/backend.");
  }
  const client = redisPkg.createClient({ url: redisUrl });
  client.on("error", (error) => logger?.warn?.("federation.redis_error", { message: error.message }));
  await client.connect();
  logger?.info?.("federation.redis_connected", { url: redisUrl.replace(/\/\/[^@]+@/, "//***@") });
  return client;
}

async function connectMongo(mongoUrl, dbName, logger) {
  if (!mongoUrl) return null;
  let mongoPkg;
  try {
    mongoPkg = await import("mongodb");
  } catch {
    throw new Error("MongoURL is set, but the 'mongodb' npm package is not installed. Run 'npm install' in server/backend.");
  }
  const client = new mongoPkg.MongoClient(mongoUrl, { serverSelectionTimeoutMS: 10_000 });
  await client.connect();
  const db = client.db(dbName);
  await Promise.all([
    db.collection("progression").createIndex({ profileId: 1 }, { unique: true }),
    db.collection("nodes").createIndex({ keyHash: 1 }, { unique: true }),
    db.collection("anomalies").createIndex({ nodeId: 1, createdAt: -1 }),
    db.collection("anticheat_reports").createIndex({ profileId: 1, createdAt: -1 }),
    db.collection("anticheat_reports").createIndex({ nodeId: 1, createdAt: -1 }),
  ]);
  logger?.info?.("federation.mongo_connected", { database: dbName });
  return { client, db };
}

function ensureColumn(db, table, column, definition) {
  const cols = db.prepare(`PRAGMA table_info(${table})`).all().map((c) => c.name);
  if (!cols.includes(column)) {
    db.exec(`ALTER TABLE ${table} ADD COLUMN ${column} ${definition};`);
  }
}

export async function createFederationStore({ directory, federation, logger }) {
  fs.mkdirSync(directory, { recursive: true, mode: 0o700 });
  const dbPath = path.join(directory, "federation.sqlite");
  const db = new DatabaseSync(dbPath, { enableForeignKeyConstraints: true, enableDoubleQuotedStringLiterals: false });
  db.exec(`
    PRAGMA busy_timeout = 5000;
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = FULL;
    CREATE TABLE IF NOT EXISTS federation_nodes (
      id TEXT PRIMARY KEY,
      name TEXT NOT NULL,
      key_hash TEXT NOT NULL UNIQUE,
      status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'revoked', 'quarantined')),
      allow_ranked INTEGER NOT NULL DEFAULT 1 CHECK (allow_ranked IN (0, 1)),
      max_xp_multiplier REAL NOT NULL DEFAULT 1.0,
      created_at INTEGER NOT NULL,
      revoked_at INTEGER,
      last_seen_at INTEGER,
      public_address TEXT NOT NULL DEFAULT '',
      total_matches INTEGER NOT NULL DEFAULT 0,
      total_xp_awarded INTEGER NOT NULL DEFAULT 0,
      anomaly_count INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE TABLE IF NOT EXISTS federation_anomalies (
      id TEXT PRIMARY KEY,
      node_id TEXT NOT NULL,
      profile_id TEXT NOT NULL DEFAULT '',
      reason TEXT NOT NULL,
      details TEXT NOT NULL DEFAULT '{}',
      created_at INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS federation_anomalies_node ON federation_anomalies(node_id, created_at);
    CREATE TABLE IF NOT EXISTS federation_anticheat_reports (
      id TEXT PRIMARY KEY,
      node_id TEXT NOT NULL,
      node_name TEXT NOT NULL DEFAULT '',
      profile_id TEXT NOT NULL,
      username TEXT NOT NULL DEFAULT '',
      match_id TEXT NOT NULL DEFAULT '',
      shots_over_cadence INTEGER NOT NULL DEFAULT 0,
      implausible_moves INTEGER NOT NULL DEFAULT 0,
      rejected_hits TEXT NOT NULL DEFAULT '{}',
      created_at INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS federation_anticheat_profile ON federation_anticheat_reports(profile_id, created_at);
    CREATE INDEX IF NOT EXISTS federation_anticheat_node ON federation_anticheat_reports(node_id, created_at);
  `);

  // Non-destructive column migrations for existing federation.sqlite databases.
  ensureColumn(db, "federation_nodes", "allow_progression", "INTEGER NOT NULL DEFAULT 1 CHECK (allow_progression IN (0, 1))");
  ensureColumn(db, "federation_nodes", "allow_playlists", "INTEGER NOT NULL DEFAULT 1 CHECK (allow_playlists IN (0, 1))");
  ensureColumn(db, "federation_nodes", "allow_friends", "INTEGER NOT NULL DEFAULT 1 CHECK (allow_friends IN (0, 1))");
  ensureColumn(db, "federation_nodes", "requested_progression", "INTEGER NOT NULL DEFAULT 0 CHECK (requested_progression IN (0, 1))");
  ensureColumn(db, "federation_nodes", "requested_playlists", "INTEGER NOT NULL DEFAULT 0 CHECK (requested_playlists IN (0, 1))");
  ensureColumn(db, "federation_nodes", "requested_friends", "INTEGER NOT NULL DEFAULT 0 CHECK (requested_friends IN (0, 1))");
  ensureColumn(db, "federation_nodes", "version", "TEXT NOT NULL DEFAULT ''");
  ensureColumn(db, "federation_nodes", "outdated", "INTEGER NOT NULL DEFAULT 0 CHECK (outdated IN (0, 1))");
  ensureColumn(db, "federation_nodes", "hit_checks", "TEXT NOT NULL DEFAULT 'block'");

  const redis = federation.role === "central" ? await connectRedis(federation.redisUrl, logger) : null;
  const mongo = federation.role === "central" ? await connectMongo(federation.mongoUrl, federation.mongoDatabase, logger) : null;

  if (mongo) {
    const remoteNodes = await mongo.db.collection("nodes").find({}).toArray();
    const upsertNode = db.prepare(`
      INSERT INTO federation_nodes (
        id, name, key_hash, status, allow_ranked, allow_progression, allow_playlists, allow_friends,
        requested_progression, requested_playlists, requested_friends, version, outdated, hit_checks,
        max_xp_multiplier, created_at, revoked_at, last_seen_at, public_address, total_matches, total_xp_awarded, anomaly_count
      )
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(id) DO UPDATE SET
        name = excluded.name, key_hash = excluded.key_hash, status = excluded.status,
        allow_ranked = excluded.allow_ranked, allow_progression = excluded.allow_progression,
        allow_playlists = excluded.allow_playlists, allow_friends = excluded.allow_friends,
        requested_progression = excluded.requested_progression, requested_playlists = excluded.requested_playlists,
        requested_friends = excluded.requested_friends, version = excluded.version,
        outdated = excluded.outdated, hit_checks = excluded.hit_checks,
        max_xp_multiplier = excluded.max_xp_multiplier,
        revoked_at = excluded.revoked_at, last_seen_at = excluded.last_seen_at,
        public_address = excluded.public_address, total_matches = excluded.total_matches,
        total_xp_awarded = excluded.total_xp_awarded, anomaly_count = excluded.anomaly_count
    `);
    for (const n of remoteNodes) {
      const allowProg = n.allowProgression ?? n.allowRanked ?? true;
      upsertNode.run(
        n.id, n.name, n.keyHash, n.status ?? "active", allowProg ? 1 : 0, allowProg ? 1 : 0,
        (n.allowPlaylists ?? true) ? 1 : 0, (n.allowFriends ?? true) ? 1 : 0,
        n.requestedProgression ? 1 : 0, n.requestedPlaylists ? 1 : 0, n.requestedFriends ? 1 : 0,
        String(n.version ?? ""), n.outdated ? 1 : 0, String(n.hitChecks ?? "block"),
        n.maxXpMultiplier ?? 1.0,
        n.createdAt ?? Date.now(), n.revokedAt ?? null, n.lastSeenAt ?? null, n.publicAddress ?? "",
        n.totalMatches ?? 0, n.totalXpAwarded ?? 0, n.anomalyCount ?? 0,
      );
      if (redis && n.status !== "active") {
        await redis.set(`bc:node:revoked:${n.id}`, n.status);
      }
    }
  }

  let pendingWrites = Promise.resolve();
  function queueWrite(label, task) {
    if (!mongo) return;
    pendingWrites = pendingWrites.then(task).catch((error) => {
      logger?.error?.("federation.mongo_write_failed", { label, message: error.message });
    });
  }

  function formatNode(row) {
    if (!row) return null;
    const allowProgression = Boolean(row.allow_progression && row.allow_ranked);
    const allowPlaylists = Boolean(row.allow_playlists);
    const allowFriends = Boolean(row.allow_friends);
    const requestedProgression = Boolean(row.requested_progression);
    const requestedPlaylists = Boolean(row.requested_playlists);
    const requestedFriends = Boolean(row.requested_friends);
    const outdated = Boolean(row.outdated);
    const hitChecks = row.hit_checks || "block";
    return {
      id: row.id,
      name: row.name,
      status: row.status,
      allowRanked: allowProgression,
      allowProgression,
      allowPlaylists,
      allowFriends,
      requestedSync: {
        progression: requestedProgression,
        playlists: requestedPlaylists,
        friends: requestedFriends,
      },
      effectiveSync: {
        progression: allowProgression && requestedProgression && !outdated && hitChecks === "block",
        playlists: allowPlaylists && requestedPlaylists,
        friends: allowFriends && requestedFriends,
      },
      version: row.version || "",
      outdated,
      hitChecks,
      maxXpMultiplier: row.max_xp_multiplier,
      createdAt: row.created_at,
      revokedAt: row.revoked_at,
      lastSeenAt: row.last_seen_at,
      publicAddress: row.public_address,
      totalMatches: row.total_matches,
      totalXpAwarded: row.total_xp_awarded,
      anomalyCount: row.anomaly_count,
    };
  }

  function syncNodeToMongo(row) {
    if (!mongo || !row) return;
    queueWrite(`node:${row.id}`, async () => {
      await mongo.db.collection("nodes").updateOne(
        { id: row.id },
        {
          $set: {
            id: row.id,
            name: row.name,
            keyHash: row.key_hash,
            status: row.status,
            allowRanked: Boolean(row.allow_ranked),
            allowProgression: Boolean(row.allow_progression),
            allowPlaylists: Boolean(row.allow_playlists),
            allowFriends: Boolean(row.allow_friends),
            requestedProgression: Boolean(row.requested_progression),
            requestedPlaylists: Boolean(row.requested_playlists),
            requestedFriends: Boolean(row.requested_friends),
            version: row.version || "",
            outdated: Boolean(row.outdated),
            hitChecks: row.hit_checks || "block",
            maxXpMultiplier: row.max_xp_multiplier,
            createdAt: row.created_at,
            revokedAt: row.revoked_at,
            lastSeenAt: row.last_seen_at,
            publicAddress: row.public_address,
            totalMatches: row.total_matches,
            totalXpAwarded: row.total_xp_awarded,
            anomalyCount: row.anomaly_count,
          },
        },
        { upsert: true },
      );
    });
  }

  const byId = db.prepare("SELECT * FROM federation_nodes WHERE id = ?");
  const byHash = db.prepare("SELECT * FROM federation_nodes WHERE key_hash = ?");
  const localHandoffs = new Map();

  function createNode(name, { allowProgression, allowRanked = true, allowPlaylists = true, allowFriends = true, maxXpMultiplier = 1.0 } = {}) {
    const cleanName = String(name ?? "").trim();
    if (!cleanName || cleanName.length > 64) throw new Error("node name must be 1–64 characters");
    const mult = Number(maxXpMultiplier);
    if (!Number.isFinite(mult) || mult < 0 || mult > 1) throw new Error("maxXpMultiplier must be 0.0–1.0");
    const prog = allowProgression !== undefined ? Boolean(allowProgression) : Boolean(allowRanked);
    const id = randomUUID();
    const key = `${KEY_PREFIX}${randomBytes(32).toString("hex")}`;
    const keyHash = hashKey(key);
    const now = Date.now();
    db.prepare(`
      INSERT INTO federation_nodes (
        id, name, key_hash, status, allow_ranked, allow_progression, allow_playlists, allow_friends, max_xp_multiplier, created_at
      )
      VALUES (?, ?, ?, 'active', ?, ?, ?, ?, ?, ?)
    `).run(id, cleanName, keyHash, prog ? 1 : 0, prog ? 1 : 0, allowPlaylists ? 1 : 0, allowFriends ? 1 : 0, mult, now);
    const row = byId.get(id);
    syncNodeToMongo(row);
    return { ...formatNode(row), key };
  }

  function updateNodePermissions(nodeId, updates = {}) {
    const row = byId.get(nodeId);
    if (!row) throw new Error(`unknown node ${nodeId}`);
    const allowProgression = updates.allowProgression !== undefined
      ? Boolean(updates.allowProgression)
      : updates.allowRanked !== undefined ? Boolean(updates.allowRanked) : Boolean(row.allow_progression);
    const allowPlaylists = updates.allowPlaylists !== undefined ? Boolean(updates.allowPlaylists) : Boolean(row.allow_playlists);
    const allowFriends = updates.allowFriends !== undefined ? Boolean(updates.allowFriends) : Boolean(row.allow_friends);
    const maxXpMultiplier = updates.maxXpMultiplier !== undefined ? Number(updates.maxXpMultiplier) : row.max_xp_multiplier;
    if (!Number.isFinite(maxXpMultiplier) || maxXpMultiplier < 0 || maxXpMultiplier > 1) {
      throw new Error("maxXpMultiplier must be 0.0–1.0");
    }
    db.prepare(`
      UPDATE federation_nodes
      SET allow_ranked = ?, allow_progression = ?, allow_playlists = ?, allow_friends = ?, max_xp_multiplier = ?
      WHERE id = ?
    `).run(allowProgression ? 1 : 0, allowProgression ? 1 : 0, allowPlaylists ? 1 : 0, allowFriends ? 1 : 0, maxXpMultiplier, nodeId);
    const updated = byId.get(nodeId);
    syncNodeToMongo(updated);
    return formatNode(updated);
  }

  async function authenticateNode(rawKey) {
    if (typeof rawKey !== "string" || !rawKey.startsWith(KEY_PREFIX)) return null;
    const row = byHash.get(hashKey(rawKey));
    if (!row) return null;
    if (redis) {
      const revoked = await redis.get(`bc:node:revoked:${row.id}`);
      if (revoked) return { ...formatNode(row), status: revoked, authorized: false };
    }
    return { ...formatNode(row), authorized: row.status === "active" };
  }

  function revokeNode(nodeId) {
    const row = byId.get(nodeId);
    if (!row) throw new Error(`unknown node ${nodeId}`);
    const now = Date.now();
    db.prepare("UPDATE federation_nodes SET status = 'revoked', revoked_at = ? WHERE id = ?").run(now, nodeId);
    const updated = byId.get(nodeId);
    syncNodeToMongo(updated);
    if (redis) void redis.set(`bc:node:revoked:${nodeId}`, "revoked");
    return formatNode(updated);
  }

  function restoreNode(nodeId) {
    const row = byId.get(nodeId);
    if (!row) throw new Error(`unknown node ${nodeId}`);
    db.prepare("UPDATE federation_nodes SET status = 'active', revoked_at = NULL WHERE id = ?").run(nodeId);
    const updated = byId.get(nodeId);
    syncNodeToMongo(updated);
    if (redis) void redis.del(`bc:node:revoked:${nodeId}`);
    return formatNode(updated);
  }

  function listNodes() {
    return db.prepare("SELECT * FROM federation_nodes ORDER BY created_at DESC").all().map(formatNode);
  }

  async function recordHeartbeat(nodeId, info = {}) {
    const now = Date.now();
    const publicAddress = String(info.publicAddress ?? "").slice(0, 256);
    const version = String(info.version ?? "").slice(0, 64);
    const outdated = info.outdated ? 1 : 0;
    const hitChecks = String(info.hitChecks ?? "block").toLowerCase().slice(0, 16) || "block";
    const reqSync = info.requestedSync && typeof info.requestedSync === "object" ? info.requestedSync : {};
    db.prepare(`
      UPDATE federation_nodes
      SET last_seen_at = ?, public_address = ?, version = ?, outdated = ?, hit_checks = ?,
          requested_progression = ?, requested_playlists = ?, requested_friends = ?
      WHERE id = ?
    `).run(
      now, publicAddress, version, outdated, hitChecks,
      reqSync.progression ? 1 : 0, reqSync.playlists ? 1 : 0, reqSync.friends ? 1 : 0,
      nodeId,
    );
    if (redis) {
      await redis.set(`bc:node:heartbeat:${nodeId}`, JSON.stringify({ ...info, seenAt: now }), { EX: HEARTBEAT_TTL_SECONDS });
    }
    const updated = byId.get(nodeId);
    syncNodeToMongo(updated);
    return formatNode(updated);
  }

  function recordMatchStats(nodeId, xpAwarded) {
    const xp = Math.max(0, Math.trunc(Number(xpAwarded) || 0));
    db.prepare("UPDATE federation_nodes SET total_matches = total_matches + 1, total_xp_awarded = total_xp_awarded + ?, last_seen_at = ? WHERE id = ?")
      .run(xp, Date.now(), nodeId);
    syncNodeToMongo(byId.get(nodeId));
  }

  function recordAnomaly(nodeId, profileId, reason, details = {}) {
    const id = randomUUID();
    const now = Date.now();
    db.prepare("INSERT INTO federation_anomalies (id, node_id, profile_id, reason, details, created_at) VALUES (?, ?, ?, ?, ?, ?)")
      .run(id, nodeId, profileId ?? "", String(reason), JSON.stringify(details), now);
    db.prepare("UPDATE federation_nodes SET anomaly_count = anomaly_count + 1 WHERE id = ?").run(nodeId);

    const recent = db.prepare("SELECT COUNT(*) AS c FROM federation_anomalies WHERE node_id = ? AND created_at >= ?")
      .get(nodeId, now - 3_600_000).c;
    let quarantined = false;
    if (recent >= QUARANTINE_THRESHOLD_PER_HOUR) {
      db.prepare("UPDATE federation_nodes SET status = 'quarantined' WHERE id = ? AND status = 'active'").run(nodeId);
      if (redis) void redis.set(`bc:node:revoked:${nodeId}`, "quarantined");
      quarantined = true;
      logger?.warn?.("federation.node_quarantined", { nodeId, recentAnomalies: recent });
    }
    syncNodeToMongo(byId.get(nodeId));
    queueWrite(`anomaly:${id}`, async () => {
      await mongo.db.collection("anomalies").insertOne({ id, nodeId, profileId: profileId ?? "", reason: String(reason), details, createdAt: now });
    });
    return { id, quarantined, recentAnomalies: recent };
  }

  function auditAnomalies(nodeId = null, limit = 50) {
    const capped = Math.max(1, Math.min(200, Number(limit) || 50));
    const rows = nodeId
      ? db.prepare("SELECT * FROM federation_anomalies WHERE node_id = ? ORDER BY created_at DESC LIMIT ?").all(nodeId, capped)
      : db.prepare("SELECT * FROM federation_anomalies ORDER BY created_at DESC LIMIT ?").all(capped);
    return rows.map((r) => ({
      id: r.id, nodeId: r.node_id, profileId: r.profile_id,
      reason: r.reason, details: JSON.parse(r.details), createdAt: r.created_at,
    }));
  }

  function recordAntiCheatReport(nodeId, nodeName, report = {}) {
    const id = randomUUID();
    const now = Date.now();
    const profileId = String(report.profileId ?? "").trim();
    if (!profileId) throw new Error("missing profileId in anti-cheat report");
    const username = String(report.username ?? "").slice(0, 64);
    const matchId = String(report.matchId ?? "").slice(0, 128);
    const shotsOverCadence = Math.max(0, Math.trunc(Number(report.shotsOverCadence) || 0));
    const implausibleMoves = Math.max(0, Math.trunc(Number(report.implausibleMoves) || 0));
    const rejectedHits = report.rejectedHits && typeof report.rejectedHits === "object" && !Array.isArray(report.rejectedHits)
      ? report.rejectedHits : {};
    db.prepare(`
      INSERT INTO federation_anticheat_reports
        (id, node_id, node_name, profile_id, username, match_id, shots_over_cadence, implausible_moves, rejected_hits, created_at)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    `).run(id, String(nodeId), String(nodeName ?? "").slice(0, 64), profileId, username, matchId,
      shotsOverCadence, implausibleMoves, JSON.stringify(rejectedHits), now);
    const entry = {
      id, nodeId: String(nodeId), nodeName: String(nodeName ?? ""), profileId, username, matchId,
      shotsOverCadence, implausibleMoves, rejectedHits, createdAt: now,
    };
    queueWrite(`anticheat:${id}`, async () => {
      await mongo.db.collection("anticheat_reports").insertOne(entry);
    });
    return entry;
  }

  function listAntiCheatReports(filter = null, limit = 50) {
    const capped = Math.max(1, Math.min(200, Number(limit) || 50));
    const clean = filter && filter !== "all" ? String(filter).trim() : null;
    const rows = clean
      ? db.prepare(`SELECT * FROM federation_anticheat_reports
          WHERE node_id = ? OR profile_id = ? ORDER BY created_at DESC LIMIT ?`).all(clean, clean, capped)
      : db.prepare("SELECT * FROM federation_anticheat_reports ORDER BY created_at DESC LIMIT ?").all(capped);
    return rows.map((r) => ({
      id: r.id,
      nodeId: r.node_id,
      nodeName: r.node_name,
      profileId: r.profile_id,
      username: r.username,
      matchId: r.match_id,
      shotsOverCadence: r.shots_over_cadence,
      implausibleMoves: r.implausible_moves,
      rejectedHits: JSON.parse(r.rejected_hits),
      createdAt: r.created_at,
    }));
  }

  async function createSsoHandoff(profileId, { queueBypass = false } = {}) {
    const code = `${HANDOFF_PREFIX}${randomBytes(24).toString("base64url")}`;
    const payload = { profileId: String(profileId), queueBypass: Boolean(queueBypass), createdAt: Date.now() };
    if (redis) {
      await redis.set(`bc:sso:handoff:${hashKey(code)}`, JSON.stringify(payload), { EX: SSO_TTL_SECONDS });
    } else {
      const now = Date.now();
      for (const [k, entry] of localHandoffs) {
        if (entry.expiresAt <= now) localHandoffs.delete(k);
      }
      if (localHandoffs.size >= MAX_LOCAL_HANDOFFS) {
        localHandoffs.delete(localHandoffs.keys().next().value);
      }
      localHandoffs.set(hashKey(code), { ...payload, expiresAt: now + SSO_TTL_SECONDS * 1000 });
    }
    return { handoffCode: code, expiresInSeconds: SSO_TTL_SECONDS };
  }

  async function consumeSsoHandoff(code) {
    if (typeof code !== "string" || !code.startsWith(HANDOFF_PREFIX) || code.length > 256) return null;
    const hashed = hashKey(code);
    if (redis) {
      const key = `bc:sso:handoff:${hashed}`;
      const raw = await redis.getDel(key);
      if (!raw) return null;
      try { return JSON.parse(raw); } catch { return null; }
    }
    const entry = localHandoffs.get(hashed);
    localHandoffs.delete(hashed);
    if (!entry || entry.expiresAt <= Date.now()) return null;
    return { profileId: entry.profileId, queueBypass: entry.queueBypass, createdAt: entry.createdAt };
  }

  /// Persists a player's full progression & inventory document to MongoDB (no-op if MongoDB is disabled).
  function syncPlayerProgression(auth, profileId) {
    if (!mongo || !auth || !profileId) return;
    const account = auth.findAccount(profileId);
    if (!account) return;
    const doc = {
      profileId,
      username: account.username,
      kind: account.kind,
      banned: Boolean(account.banned),
      progression: auth.progression(profileId) ?? null,
      weapons: auth.weaponProgressions(profileId),
      stats: auth.playerStats(profileId),
      challengeState: auth.challengeState(profileId) ?? null,
      prestigeState: auth.prestigeState(profileId) ?? null,
      rewardsProgress: auth.rewardsProgress(profileId),
      rewardsGranted: auth.rewardsGranted(profileId),
      inventory: auth.inventory(profileId),
      lastMatchResult: auth.lastMatchResult(profileId) ?? null,
      updatedAt: Date.now(),
    };
    queueWrite(`progression:${profileId}`, async () => {
      await mongo.db.collection("progression").updateOne(
        { profileId },
        { $set: doc },
        { upsert: true },
      );
    });
  }

  /// Hydrates player progression from MongoDB into the local SQLite cache on Central startup.
  async function hydrateProgression(auth) {
    if (!mongo || !auth) return 0;
    const docs = await mongo.db.collection("progression").find({}).toArray();
    let restored = 0;
    for (const doc of docs) {
      if (!auth.findAccount(doc.profileId)) continue;
      if (doc.progression) auth.saveProgression(doc.profileId, doc.progression);
      if (Array.isArray(doc.weapons) && doc.weapons.length) auth.saveWeaponProgressions(doc.profileId, doc.weapons);
      if (Array.isArray(doc.stats) && doc.stats.length) {
        auth.savePlayerStats(doc.profileId, doc.stats.map((s) => [s.stat_uid, s.value]));
      }
      if (doc.challengeState != null) auth.saveChallengeState(doc.profileId, doc.challengeState);
      if (doc.prestigeState != null) auth.savePrestigeState(doc.profileId, doc.prestigeState);
      if (Array.isArray(doc.rewardsProgress)) auth.saveRewardsProgress(doc.profileId, doc.rewardsProgress.map((r) => [r.track_id, r.xp]));
      if (Array.isArray(doc.rewardsGranted)) auth.restoreRewardsGranted(doc.profileId, doc.rewardsGranted.map((r) => [r.store_uid, r.quantity]));
      if (Array.isArray(doc.inventory) && doc.inventory.length) {
        auth.grantItems(doc.profileId, doc.inventory.map((i) => i.store_uid));
      }
      restored += 1;
    }
    if (restored > 0) logger?.info?.("federation.mongo_hydrated", { players: restored });
    return restored;
  }

  async function close() {
    await pendingWrites;
    if (redis) await redis.quit().catch(() => {});
    if (mongo) await mongo.client.close().catch(() => {});
    db.close();
  }

  return Object.freeze({
    redis,
    mongoEnabled: Boolean(mongo),
    redisEnabled: Boolean(redis),
    createNode,
    updateNodePermissions,
    authenticateNode,
    revokeNode,
    restoreNode,
    listNodes,
    recordHeartbeat,
    recordMatchStats,
    recordAnomaly,
    auditAnomalies,
    recordAntiCheatReport,
    listAntiCheatReports,
    createSsoHandoff,
    consumeSsoHandoff,
    syncPlayerProgression,
    hydrateProgression,
    close,
  });
}
