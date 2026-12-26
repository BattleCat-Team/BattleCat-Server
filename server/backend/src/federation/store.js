// Central federation storage: revocable node key registry, anomaly auditing, optional Redis
// ephemeral cache, and optional MongoDB durable progression sync.
import { createHash, randomBytes, randomUUID } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";

const KEY_PREFIX = "bc_node_";
const QUARANTINE_THRESHOLD_PER_HOUR = 5;
const HEARTBEAT_TTL_SECONDS = 90;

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
  ]);
  logger?.info?.("federation.mongo_connected", { database: dbName });
  return { client, db };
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
      region TEXT NOT NULL DEFAULT '',
      game_ports TEXT NOT NULL DEFAULT '{}',
      players INTEGER NOT NULL DEFAULT 0,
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
  `);

  const nodeCols = new Set(db.prepare("PRAGMA table_info(federation_nodes)").all().map((c) => c.name));
  if (!nodeCols.has("region")) db.exec("ALTER TABLE federation_nodes ADD COLUMN region TEXT NOT NULL DEFAULT ''");
  if (!nodeCols.has("game_ports")) db.exec("ALTER TABLE federation_nodes ADD COLUMN game_ports TEXT NOT NULL DEFAULT '{}'");
  if (!nodeCols.has("players")) db.exec("ALTER TABLE federation_nodes ADD COLUMN players INTEGER NOT NULL DEFAULT 0");

  const redis = federation.role === "central" ? await connectRedis(federation.redisUrl, logger) : null;
  const mongo = federation.role === "central" ? await connectMongo(federation.mongoUrl, federation.mongoDatabase, logger) : null;

  if (mongo) {
    const remoteNodes = await mongo.db.collection("nodes").find({}).toArray();
    const upsertNode = db.prepare(`
      INSERT INTO federation_nodes (id, name, key_hash, status, allow_ranked, max_xp_multiplier, created_at, revoked_at, last_seen_at, public_address, total_matches, total_xp_awarded, anomaly_count)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(id) DO UPDATE SET
        name = excluded.name, key_hash = excluded.key_hash, status = excluded.status,
        allow_ranked = excluded.allow_ranked, max_xp_multiplier = excluded.max_xp_multiplier,
        revoked_at = excluded.revoked_at, last_seen_at = excluded.last_seen_at,
        public_address = excluded.public_address, total_matches = excluded.total_matches,
        total_xp_awarded = excluded.total_xp_awarded, anomaly_count = excluded.anomaly_count
    `);
    for (const n of remoteNodes) {
      upsertNode.run(
        n.id, n.name, n.keyHash, n.status ?? "active", n.allowRanked ? 1 : 0, n.maxXpMultiplier ?? 1.0,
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

  function parsePorts(raw) {
    try {
      const parsed = JSON.parse(raw || "{}");
      return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
    } catch {
      return {};
    }
  }

  function formatNode(row) {
    if (!row) return null;
    return {
      id: row.id,
      name: row.name,
      status: row.status,
      allowRanked: Boolean(row.allow_ranked),
      maxXpMultiplier: row.max_xp_multiplier,
      createdAt: row.created_at,
      revokedAt: row.revoked_at,
      lastSeenAt: row.last_seen_at,
      publicAddress: row.public_address,
      region: row.region ?? "",
      gamePorts: parsePorts(row.game_ports),
      players: Number(row.players) || 0,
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

  function createNode(name, { region = "", allowRanked = true, maxXpMultiplier = 1.0 } = {}) {
    const cleanName = String(name ?? "").trim();
    if (!cleanName || cleanName.length > 64) throw new Error("node name must be 1–64 characters");
    const cleanRegion = String(region ?? "").trim().slice(0, 32);
    const mult = Number(maxXpMultiplier);
    if (!Number.isFinite(mult) || mult < 0 || mult > 1) throw new Error("maxXpMultiplier must be 0.0–1.0");
    const id = randomUUID();
    const key = `${KEY_PREFIX}${randomBytes(32).toString("hex")}`;
    const keyHash = hashKey(key);
    const now = Date.now();
    db.prepare(`
      INSERT INTO federation_nodes (id, name, key_hash, status, allow_ranked, max_xp_multiplier, created_at, region)
      VALUES (?, ?, ?, 'active', ?, ?, ?, ?)
    `).run(id, cleanName, keyHash, allowRanked ? 1 : 0, mult, now, cleanRegion);
    const row = byId.get(id);
    syncNodeToMongo(row);
    return { ...formatNode(row), key };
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

  function activeNodes(maxAgeMs = HEARTBEAT_TTL_SECONDS * 1000) {
    const cutoff = Date.now() - maxAgeMs;
    return db.prepare(`
      SELECT * FROM federation_nodes
      WHERE status = 'active' AND last_seen_at IS NOT NULL AND last_seen_at >= ? AND public_address != ''
      ORDER BY players ASC, created_at ASC
    `).all(cutoff).map(formatNode);
  }

  async function recordHeartbeat(nodeId, info = {}) {
    const now = Date.now();
    const publicAddress = String(info.publicAddress ?? "").slice(0, 256);
    const existing = byId.get(nodeId);
    const region = String(info.region ?? existing?.region ?? "").trim().slice(0, 32);
    const rawPorts = info.gamePorts && typeof info.gamePorts === "object" && !Array.isArray(info.gamePorts)
      ? info.gamePorts
      : parsePorts(existing?.game_ports);
    const gamePorts = {};
    for (const [k, v] of Object.entries(rawPorts)) {
      const port = Number(v);
      if (Number.isInteger(port) && port >= 1 && port <= 65535) gamePorts[String(k)] = port;
    }
    const players = Math.max(0, Math.trunc(Number(info.players) || 0));
    db.prepare("UPDATE federation_nodes SET last_seen_at = ?, public_address = ?, region = ?, game_ports = ?, players = ? WHERE id = ?")
      .run(now, publicAddress, region, JSON.stringify(gamePorts), players, nodeId);
    if (redis) {
      await redis.set(`bc:node:heartbeat:${nodeId}`, JSON.stringify({ ...info, region, gamePorts, players, seenAt: now }), { EX: HEARTBEAT_TTL_SECONDS });
    }
    syncNodeToMongo(byId.get(nodeId));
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
    authenticateNode,
    revokeNode,
    restoreNode,
    listNodes,
    activeNodes,
    recordHeartbeat,
    recordMatchStats,
    recordAnomaly,
    auditAnomalies,
    syncPlayerProgression,
    hydrateProgression,
    close,
  });
}
