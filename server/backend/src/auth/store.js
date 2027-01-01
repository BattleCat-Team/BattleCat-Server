import fs from "node:fs";
import path from "node:path";
import { generateKeyPairSync, randomUUID } from "node:crypto";
import { DatabaseSync } from "node:sqlite";

// Bound saved weapon setups in each Primary/Secondary slot of a custom loadout.
const MAX_WEAPON_SETUPS = 64;

export function openAccountStore(directory) {
  fs.mkdirSync(directory, { recursive: true, mode: 0o700 });
  const filename = path.join(directory, "accounts.sqlite");
  try { fs.closeSync(fs.openSync(filename, "wx", 0o600)); }
  catch (error) { if (error.code !== "EEXIST") throw error; }
  const db = new DatabaseSync(filename, { enableForeignKeyConstraints: true, enableDoubleQuotedStringLiterals: false });
  try {
    db.exec("PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
    db.exec("BEGIN IMMEDIATE");
    const version = db.prepare("PRAGMA user_version").get().user_version;
    if (version > 16) throw new Error("The account database was created by a newer server version");
    db.exec(`CREATE TABLE IF NOT EXISTS accounts (
        id TEXT PRIMARY KEY,
        username TEXT NOT NULL,
        username_key TEXT NOT NULL UNIQUE,
        password_hash TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        kind TEXT NOT NULL DEFAULT 'account' CHECK (kind IN ('account', 'open')),
        banned INTEGER NOT NULL DEFAULT 0 CHECK (banned IN (0, 1))
      ) STRICT;
      CREATE TABLE IF NOT EXISTS sessions (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL REFERENCES accounts(id),
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        epoch INTEGER NOT NULL DEFAULT 0,
        revoked_at INTEGER
      ) STRICT;
      CREATE INDEX IF NOT EXISTS sessions_user ON sessions(user_id);
      CREATE INDEX IF NOT EXISTS sessions_expires ON sessions(expires_at);
      CREATE TABLE IF NOT EXISTS settings (name TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
      CREATE TABLE IF NOT EXISTS profile_entities (
        id TEXT PRIMARY KEY,
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        space_id TEXT NOT NULL,
        type TEXT NOT NULL,
        name TEXT NOT NULL,
        tags TEXT NOT NULL,
        obj TEXT NOT NULL,
        revision INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        UNIQUE (profile_id, space_id, type, name)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS inventory (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        store_uid TEXT NOT NULL,
        quantity INTEGER NOT NULL CHECK (quantity > 0),
        PRIMARY KEY (profile_id, store_uid)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS booster_stock_used (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        store_uid TEXT NOT NULL,
        PRIMARY KEY (profile_id, store_uid)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS boosters (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        kind INTEGER NOT NULL,
        remaining_ms INTEGER NOT NULL CHECK (remaining_ms >= 0),
        PRIMARY KEY (profile_id, kind)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS booster_usage (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        participation TEXT NOT NULL,
        PRIMARY KEY (profile_id, participation)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS cosmetics (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        build TEXT NOT NULL,
        slot TEXT NOT NULL,
        item TEXT NOT NULL,
        PRIMARY KEY (profile_id, build, slot)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS loadouts (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        build TEXT NOT NULL,
        slot INTEGER NOT NULL CHECK (slot >= 0),
        loadout TEXT NOT NULL,
        PRIMARY KEY (profile_id, build, slot)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS selected_loadouts (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        build TEXT NOT NULL,
        kind TEXT NOT NULL CHECK (kind IN ('custom', 'preset')),
        value TEXT NOT NULL,
        PRIMARY KEY (profile_id, build)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS custom_playlists (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        build TEXT NOT NULL,
        playlists TEXT NOT NULL,
        PRIMARY KEY (profile_id, build)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS loadout_weapons (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        build TEXT NOT NULL,
        slot INTEGER NOT NULL CHECK (slot >= 0),
        role TEXT NOT NULL CHECK (role IN ('primary', 'secondary')),
        item TEXT NOT NULL,
        configuration TEXT NOT NULL,
        PRIMARY KEY (profile_id, build, slot, role, item)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS player_progression (
        profile_id TEXT PRIMARY KEY REFERENCES accounts(id),
        xp INTEGER NOT NULL DEFAULT 0 CHECK (xp >= 0),
        level INTEGER NOT NULL DEFAULT 1 CHECK (level >= 1),
        prestige_xp INTEGER NOT NULL DEFAULT 0 CHECK (prestige_xp >= 0),
        prestige_level INTEGER NOT NULL DEFAULT 0 CHECK (prestige_level >= 0),
        matches_played INTEGER NOT NULL DEFAULT 0 CHECK (matches_played >= 0),
        wins INTEGER NOT NULL DEFAULT 0 CHECK (wins >= 0),
        losses INTEGER NOT NULL DEFAULT 0 CHECK (losses >= 0),
        kills INTEGER NOT NULL DEFAULT 0 CHECK (kills >= 0),
        deaths INTEGER NOT NULL DEFAULT 0 CHECK (deaths >= 0),
        assists INTEGER NOT NULL DEFAULT 0 CHECK (assists >= 0),
        score INTEGER NOT NULL DEFAULT 0 CHECK (score >= 0),
        damage INTEGER NOT NULL DEFAULT 0 CHECK (damage >= 0),
        playtime_seconds INTEGER NOT NULL DEFAULT 0 CHECK (playtime_seconds >= 0),
        mmr REAL NOT NULL DEFAULT 12.5,
        faction_playtime TEXT NOT NULL DEFAULT '{}',
        stat_history TEXT NOT NULL DEFAULT '[]'
      ) STRICT;
      CREATE TABLE IF NOT EXISTS weapon_progression (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        weapon_uid TEXT NOT NULL,
        xp INTEGER NOT NULL DEFAULT 0 CHECK (xp >= 0),
        level INTEGER NOT NULL DEFAULT 1 CHECK (level >= 1),
        PRIMARY KEY (profile_id, weapon_uid)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS player_stats (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        stat_uid TEXT NOT NULL,
        value INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (profile_id, stat_uid)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS challenge_state (
        profile_id TEXT PRIMARY KEY REFERENCES accounts(id),
        state TEXT NOT NULL
      ) STRICT;
      CREATE TABLE IF NOT EXISTS prestige_state (
        profile_id TEXT PRIMARY KEY REFERENCES accounts(id),
        state TEXT NOT NULL
      ) STRICT;
      CREATE TABLE IF NOT EXISTS last_match_results (
        profile_id TEXT PRIMARY KEY REFERENCES accounts(id),
        result_json TEXT NOT NULL,
        updated_at INTEGER NOT NULL
      ) STRICT;
      CREATE TABLE IF NOT EXISTS rewards_progress (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        track_id TEXT NOT NULL,
        xp INTEGER NOT NULL CHECK (xp >= 0),
        PRIMARY KEY (profile_id, track_id)
      ) STRICT;
      CREATE TABLE IF NOT EXISTS rewards_granted (
        profile_id TEXT NOT NULL REFERENCES accounts(id),
        store_uid TEXT NOT NULL,
        quantity INTEGER NOT NULL CHECK (quantity > 0),
        PRIMARY KEY (profile_id, store_uid)
      ) STRICT;`);
    if (version === 1) {
      db.exec(`ALTER TABLE accounts ADD COLUMN kind TEXT NOT NULL DEFAULT 'account' CHECK (kind IN ('account', 'open'));
        ALTER TABLE sessions ADD COLUMN epoch INTEGER NOT NULL DEFAULT 0;
        UPDATE accounts SET username_key = 'account/' || username_key;
        UPDATE sessions SET revoked_at = 0 WHERE revoked_at IS NULL;
        PRAGMA user_version = 2;`);
    }
    if (version < 6) {
      for (const role of ["primary", "secondary"]) {
        db.exec(`INSERT INTO loadout_weapons (profile_id, build, slot, role, item, configuration)
          SELECT profile_id, build, slot, '${role}', json_extract(loadout, '$.loadout.${role}.item'),
            json_extract(loadout, '$.loadout.${role}') FROM loadouts
          WHERE json_extract(loadout, '$.loadout.${role}.item') != '00000000000000000000000000000000'`);
      }
      db.exec("PRAGMA user_version = 6");
    }
    if (version < 8) {
      db.exec("PRAGMA user_version = 8");
    }
    if (version < 9) db.exec(`
      CREATE TABLE IF NOT EXISTS friendships (
        first_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        second_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        requester_id TEXT NOT NULL CHECK (requester_id IN (first_id, second_id)),
        accepted INTEGER NOT NULL CHECK (accepted IN (0, 1)),
        PRIMARY KEY (first_id, second_id),
        CHECK (first_id < second_id)
      ) STRICT;
      CREATE INDEX IF NOT EXISTS friendships_second ON friendships(second_id);
      CREATE TABLE IF NOT EXISTS party_rosters (
        id TEXT PRIMARY KEY, group_id TEXT NOT NULL UNIQUE, build TEXT NOT NULL,
        deadline INTEGER NOT NULL, roster TEXT NOT NULL
      ) STRICT;
      PRAGMA user_version = 9;
    `);
    if (version < 10) {
      db.exec("ALTER TABLE friendships ADD COLUMN last_modified_at INTEGER NOT NULL DEFAULT 0");
      db.prepare("UPDATE friendships SET last_modified_at = ?").run(Date.now());
      db.exec("PRAGMA user_version = 10");
    }
    if (version < 11) {
      db.exec(`CREATE TABLE IF NOT EXISTS discord_links (
          discord_id TEXT PRIMARY KEY,
          account_id TEXT NOT NULL UNIQUE REFERENCES accounts(id) ON DELETE CASCADE
        ) STRICT;
        PRAGMA user_version = 11;`);
    }
    if (version < 12) {
      db.exec(`ALTER TABLE accounts ADD COLUMN username_changes INTEGER NOT NULL DEFAULT 0 CHECK (username_changes >= 0);
        ALTER TABLE accounts ADD COLUMN avatar_url TEXT;
        ALTER TABLE sessions ADD COLUMN discord_access_token TEXT;
        PRAGMA user_version = 12;`);
    }
    if (version < 13) {
      const cols = db.prepare("PRAGMA table_info(accounts)").all().map(c => c.name);
      if (!cols.includes("attachments_unlocked")) {
        db.exec("ALTER TABLE accounts ADD COLUMN attachments_unlocked INTEGER NOT NULL DEFAULT 0 CHECK (attachments_unlocked IN (0, 1));");
      }
      db.exec("PRAGMA user_version = 13;");
    }
    if (version < 14) {
      const cols = db.prepare("PRAGMA table_info(accounts)").all().map(c => c.name);
      if (!cols.includes("central_banned")) {
        db.exec("ALTER TABLE accounts ADD COLUMN central_banned INTEGER NOT NULL DEFAULT 0 CHECK (central_banned IN (0, 1));");
      }
      db.exec("PRAGMA user_version = 14;");
    }
    if (version < 15) {
      db.exec(`CREATE TABLE IF NOT EXISTS player_flags (
          account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
          match_id TEXT NOT NULL,
          created_at INTEGER NOT NULL,
          details TEXT NOT NULL,
          PRIMARY KEY (account_id, match_id)
        ) STRICT;
        PRAGMA user_version = 15;`);
    }
    if (version < 16) {
      const cols = db.prepare("PRAGMA table_info(accounts)").all().map(c => c.name);
      if (!cols.includes("chat_banned_until")) {
        db.exec("ALTER TABLE accounts ADD COLUMN chat_banned_until INTEGER NOT NULL DEFAULT 0 CHECK (chat_banned_until >= 0);");
      }
      db.exec("PRAGMA user_version = 16;");
    }
    db.exec("COMMIT");
    let signingKey = db.prepare("SELECT value FROM settings WHERE name = 'signing_key'").get()?.value;
    if (!signingKey) {
      const generated = generateKeyPairSync("rsa", { modulusLength: 2048,
        privateKeyEncoding: { type: "pkcs8", format: "pem" }, publicKeyEncoding: { type: "spki", format: "pem" } });
      db.prepare("INSERT OR IGNORE INTO settings (name, value) VALUES ('signing_key', ?)").run(generated.privateKey);
      signingKey = db.prepare("SELECT value FROM settings WHERE name = 'signing_key'").get().value;
    }
    const byName = db.prepare("SELECT * FROM accounts WHERE username_key = ?");
    const byId = db.prepare("SELECT * FROM accounts WHERE id = ?");
    const activeSession = db.prepare(`SELECT s.id AS session_id, s.created_at AS session_created_at,
      s.expires_at AS session_expires_at, s.discord_access_token AS session_discord_access_token, a.*
      FROM sessions s JOIN accounts a ON a.id = s.user_id
      WHERE s.id = ? AND s.revoked_at IS NULL AND s.expires_at > ? AND a.banned = 0 AND a.central_banned = 0
        AND s.epoch = CAST((SELECT value FROM settings WHERE name = 'auth_epoch') AS INTEGER)`);

    function transaction(action) {
      db.exec("BEGIN IMMEDIATE");
      try { const result = action(); db.exec("COMMIT"); return result; }
      catch (error) { db.exec("ROLLBACK"); throw error; }
    }

    return Object.freeze({
      signingKey,
      publishPublicKey(pem) {
        db.prepare("INSERT OR REPLACE INTO settings (name, value) VALUES ('public_key', ?)").run(pem);
      },
      publishAllowedBuilds(builds) {
        db.prepare("INSERT OR REPLACE INTO settings (name, value) VALUES ('allowed_builds', ?)").run(builds.join(","));
      },
      findByName: (name, kind = "account") => byName.get(`${kind}/${name.toLowerCase()}`),
      findById: id => byId.get(id),
      searchPlayers(profileId, kind, query) {
        const prefix = `${kind}/${query.toLowerCase()}`;
        return db.prepare(`SELECT id, username FROM accounts WHERE kind = ? AND banned = 0 AND central_banned = 0 AND id != ?
            AND username_key >= ? AND username_key < ? ORDER BY username_key LIMIT 20`)
          .all(kind, profileId, prefix, prefix + "\u{10ffff}");
      },
      relationships(profileId) {
        return db.prepare(`SELECT a.id, a.username, f.requester_id AS requesterId, f.accepted,
            f.last_modified_at AS lastModifiedAt FROM friendships f
          JOIN accounts a ON a.id = CASE WHEN f.first_id = ? THEN f.second_id ELSE f.first_id END
          WHERE (f.first_id = ? OR f.second_id = ?) AND a.banned = 0 AND a.central_banned = 0 ORDER BY a.username_key`)
          .all(profileId, profileId, profileId);
      },
      changeFriendship(profileId, peerId, action, time) {
        return transaction(() => {
          const self = byId.get(profileId);
          const peer = byId.get(peerId);
          if (!self || !peer || peer.banned || peer.central_banned || peer.kind !== self.kind || profileId === peerId) return "player_not_found";
          const pair = [profileId, peerId].sort();
          const row = db.prepare("SELECT requester_id, accepted FROM friendships WHERE first_id = ? AND second_id = ?").get(...pair);
          if (action === "send") {
            if (row && !row.accepted && row.requester_id !== profileId) return "incoming_request_exists";
            if (!row) {
              const count = db.prepare("SELECT count(*) AS total FROM friendships WHERE first_id = ? OR second_id = ?");
              if ([profileId, peerId].some(id => count.get(id, id).total >= 256)) return "friend_limit";
              db.prepare("INSERT INTO friendships VALUES (?, ?, ?, 0, ?)").run(...pair, profileId, time);
            }
          } else if (action === "accept") {
            if (!row || row.requester_id !== peerId) return "request_not_found";
            if (!row.accepted)
              db.prepare("UPDATE friendships SET accepted = 1, last_modified_at = ? WHERE first_id = ? AND second_id = ?")
                .run(time, ...pair);
          } else if (row) {
            const allowed = action === "remove" ? row.accepted
              : !row.accepted && row.requester_id === (action === "cancel" ? profileId : peerId);
            if (!allowed) return "invalid_relationship_state";
            db.prepare("DELETE FROM friendships WHERE first_id = ? AND second_id = ?").run(...pair);
          }
          return null;
        });
      },
      clearPartyRosters: () => db.exec("DELETE FROM party_rosters"),
      publishPartyRoster(id, groupId, build, deadline, roster, oldId) {
        const publish = () => db.prepare(`INSERT INTO party_rosters VALUES (?, ?, ?, ?, ?)
          ON CONFLICT (id) DO UPDATE SET deadline = excluded.deadline, roster = excluded.roster`)
          .run(id, groupId, build, deadline, JSON.stringify(roster));
        if (!oldId) return publish();
        return transaction(() => {
          db.prepare("DELETE FROM party_rosters WHERE id = ?").run(oldId);
          publish();
        });
      },
      removePartyRoster: id => db.prepare("DELETE FROM party_rosters WHERE id = ?").run(id),
      createAccount(username, passwordHash, now) {
        const id = randomUUID();
        const result = db.prepare(`INSERT OR IGNORE INTO accounts
          (id, username, username_key, password_hash, created_at) VALUES (?, ?, ?, ?, ?)`)
          .run(id, username, `account/${username.toLowerCase()}`, passwordHash, now);
        return result.changes ? byId.get(id) : null;
      },
      openProfile(username, now) {
        const key = `open/${username.toLowerCase()}`;
        db.prepare(`INSERT OR IGNORE INTO accounts
          (id, username, username_key, password_hash, created_at, kind) VALUES (?, ?, ?, '', ?, 'open')`)
          .run(randomUUID(), username, key, now);
        return byName.get(key);
      },
      upsertDiscordAccount(discordId, preferredUsername, avatarUrl, now) {
        return transaction(() => {
          const linked = db.prepare("SELECT account_id FROM discord_links WHERE discord_id = ?").get(discordId);
          if (linked) {
            if (avatarUrl) db.prepare("UPDATE accounts SET avatar_url = ? WHERE id = ?").run(avatarUrl, linked.account_id);
            return byId.get(linked.account_id);
          }
          const id = randomUUID();
          const suffix = discordId.slice(-4);
          let username = preferredUsername;
          let key = `account/${username.toLowerCase()}`;
          if (byName.get(key)) {
            const tag = `_${suffix}`;
            username = `${preferredUsername.slice(0, 24 - tag.length).replace(/[_.-]+$/u, "")}${tag}`;
            key = `account/${username.toLowerCase()}`;
          }
          for (let attempt = 0; byName.get(key); attempt += 1) {
            const tag = `_${suffix}_${attempt + 1}`;
            username = `${preferredUsername.slice(0, 24 - tag.length).replace(/[_.-]+$/u, "")}${tag}`;
            key = `account/${username.toLowerCase()}`;
          }
          db.prepare(`INSERT INTO accounts
            (id, username, username_key, password_hash, created_at, kind, avatar_url) VALUES (?, ?, ?, '', ?, 'account', ?)`)
            .run(id, username, key, now, avatarUrl ?? null);
          db.prepare("INSERT INTO discord_links (discord_id, account_id) VALUES (?, ?)").run(discordId, id);
          return byId.get(id);
        });
      },
      hasDiscordLink: accountId => Boolean(db.prepare("SELECT 1 FROM discord_links WHERE account_id = ?").get(accountId)),
      getDiscordId: accountId => db.prepare("SELECT discord_id FROM discord_links WHERE account_id = ?").get(accountId)?.discord_id ?? null,
      upsertFederatedAccount({ id, discordId, username, avatarUrl = null, usernameChanges = 0, centralBanned = false }, now) {
        return transaction(() => {
          const desiredKey = `account/${username.toLowerCase()}`;
          const existing = byId.get(id);
          const conflict = byName.get(desiredKey);
          if (conflict && conflict.id !== id) {
            const fallback = `${conflict.username.slice(0, 18)}_${conflict.id.slice(0, 4)}`;
            db.prepare("UPDATE accounts SET username = ?, username_key = ? WHERE id = ?")
              .run(fallback, `account/${fallback.toLowerCase()}`, conflict.id);
          }
          if (existing) {
            db.prepare(`UPDATE accounts SET username = ?, username_key = ?, avatar_url = ?, username_changes = ?, central_banned = ?
              WHERE id = ?`).run(username, desiredKey, avatarUrl ?? existing.avatar_url ?? null,
              Math.max(0, Math.trunc(Number(usernameChanges) || 0)), centralBanned ? 1 : 0, id);
          } else {
            db.prepare(`INSERT INTO accounts
              (id, username, username_key, password_hash, created_at, kind, avatar_url, username_changes, central_banned)
              VALUES (?, ?, ?, '', ?, 'account', ?, ?, ?)`)
              .run(id, username, desiredKey, now, avatarUrl ?? null,
                Math.max(0, Math.trunc(Number(usernameChanges) || 0)), centralBanned ? 1 : 0);
          }
          if (discordId) {
            db.prepare("DELETE FROM discord_links WHERE discord_id = ? AND account_id != ?").run(discordId, id);
            db.prepare("INSERT OR REPLACE INTO discord_links (discord_id, account_id) VALUES (?, ?)").run(discordId, id);
          }
          if (centralBanned) {
            db.prepare("UPDATE sessions SET revoked_at = ?, discord_access_token = NULL WHERE user_id = ?").run(now, id);
          }
          return byId.get(id);
        });
      },
      syncCentralBans(bannedProfileIds, now) {
        const bannedSet = new Set((bannedProfileIds ?? []).map(id => String(id).toLowerCase()));
        return transaction(() => {
          const rows = db.prepare("SELECT id, central_banned FROM accounts").all();
          let updated = 0;
          const setFlag = db.prepare("UPDATE accounts SET central_banned = ? WHERE id = ?");
          const revoke = db.prepare("UPDATE sessions SET revoked_at = ?, discord_access_token = NULL WHERE user_id = ? AND revoked_at IS NULL");
          for (const row of rows) {
            const shouldBan = bannedSet.has(row.id.toLowerCase()) ? 1 : 0;
            if (row.central_banned !== shouldBan) {
              setFlag.run(shouldBan, row.id);
              if (shouldBan) revoke.run(now, row.id);
              updated += 1;
            }
          }
          return { totalCentralBans: bannedSet.size, updated };
        });
      },
      listBannedProfiles: () => db.prepare("SELECT id FROM accounts WHERE banned = 1 OR central_banned = 1").all().map(r => r.id),
      changeUsername(accountId, newUsername, maxChanges) {
        return transaction(() => {
          const account = byId.get(accountId);
          if (!account || account.banned || account.central_banned) return { error: "account_unavailable" };
          if (account.username === newUsername) return { error: "username_unchanged" };
          if (account.username_changes >= maxChanges) return { error: "username_change_limit" };
          const key = `${account.kind}/${newUsername.toLowerCase()}`;
          const existing = byName.get(key);
          if (existing && existing.id !== accountId) return { error: "username_unavailable" };
          db.prepare("UPDATE accounts SET username = ?, username_key = ?, username_changes = username_changes + 1 WHERE id = ?")
            .run(newUsername, key, accountId);
          return { account: byId.get(accountId) };
        });
      },
      configureMode(mode, now) {
        return transaction(() => {
          const get = name => db.prepare("SELECT value FROM settings WHERE name = ?").get(name)?.value;
          const put = (name, value) => db.prepare("INSERT OR REPLACE INTO settings (name, value) VALUES (?, ?)").run(name, String(value));
          const serverId = get("server_id") ?? randomUUID();
          const previousMode = get("auth_mode") ?? "accounts";
          let epoch = Number(get("auth_epoch") ?? "0");
          if (!Number.isSafeInteger(epoch) || epoch < 0 || epoch >= Number.MAX_SAFE_INTEGER)
            throw new Error("Invalid session generation in the account database");
          if (previousMode !== mode) {
            epoch += 1;
            db.prepare("UPDATE sessions SET revoked_at = ? WHERE revoked_at IS NULL").run(now);
          }
          put("server_id", serverId);
          put("auth_mode", mode);
          put("auth_epoch", epoch);
          return { serverId, mode, epoch };
        });
      },
      currentEpoch: () => Number(db.prepare("SELECT value FROM settings WHERE name = 'auth_epoch'").get()?.value),
      createSession(accountId, passwordHash, now, expiresAt, mode, epoch, discordAccessToken = null) {
        return transaction(() => {
          const account = byId.get(accountId);
          // Recheck after password hashing, which yields to password changes and bans.
          const currentEpoch = Number(db.prepare("SELECT value FROM settings WHERE name = 'auth_epoch'").get()?.value);
          if (!account || account.banned || account.central_banned || account.password_hash !== passwordHash || currentEpoch !== epoch ||
              account.kind !== (mode === "open" ? "open" : "account")) return null;
          db.prepare("DELETE FROM sessions WHERE expires_at <= ? OR revoked_at IS NOT NULL").run(now);
          const existing = db.prepare(`SELECT id FROM sessions WHERE user_id = ?
            ORDER BY created_at DESC, rowid DESC`).all(accountId);
          for (const session of existing.slice(4))
            db.prepare("UPDATE sessions SET revoked_at = ?, discord_access_token = NULL WHERE id = ?").run(now, session.id);
          const id = randomUUID();
          db.prepare("INSERT INTO sessions (id, user_id, created_at, expires_at, epoch, discord_access_token) VALUES (?, ?, ?, ?, ?, ?)")
            .run(id, accountId, now, expiresAt, epoch, discordAccessToken);
          return { id, createdAt: now, expiresAt };
        });
      },
      findSession: (id, now) => activeSession.get(id, now),
      extendSession: (id, now, expiresAt) => db.prepare(`UPDATE sessions SET expires_at = MAX(expires_at, ?)
        WHERE id = ? AND revoked_at IS NULL AND expires_at > ?`).run(expiresAt, id, now).changes === 1,
      revokeSession: (id, now) => db.prepare("UPDATE sessions SET revoked_at = ?, discord_access_token = NULL WHERE id = ?").run(now, id),
      revokeAll: (accountId, now) => db.prepare("UPDATE sessions SET revoked_at = ?, discord_access_token = NULL WHERE user_id = ?").run(now, accountId),
      changePassword(accountId, expectedHash, newHash, sessionId, now) {
        return transaction(() => {
          const session = activeSession.get(sessionId, now);
          if (!session || session.id !== accountId || session.password_hash !== expectedHash) return false;
          db.prepare("UPDATE accounts SET password_hash = ? WHERE id = ?").run(newHash, accountId);
          db.prepare("UPDATE sessions SET revoked_at = ? WHERE user_id = ?").run(now, accountId);
          return true;
        });
      },
      setBanned(accountId, banned, now) {
        return transaction(() => {
          const result = db.prepare("UPDATE accounts SET banned = ? WHERE id = ?").run(banned ? 1 : 0, accountId);
          if (banned) db.prepare("UPDATE sessions SET revoked_at = ? WHERE user_id = ?").run(now, accountId);
          return result.changes !== 0;
        });
      },
      /// Until when (Unix seconds) the proxy drops the player's chat messages; 0 lifts the ban.
      setChatBannedUntil: (accountId, until) =>
        db.prepare("UPDATE accounts SET chat_banned_until = ? WHERE id = ?").run(until, accountId).changes !== 0,
      listEntities: (profileId, spaceId) => db.prepare(`SELECT * FROM profile_entities
        WHERE profile_id = ? AND space_id = ? ORDER BY updated_at, rowid`).all(profileId, spaceId),
      saveEntity({ profileId, spaceId, type, name, tags, obj }, now) {
        return transaction(() => {
          db.prepare(`INSERT INTO profile_entities (id, profile_id, space_id, type, name, tags, obj, revision, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?) ON CONFLICT (profile_id, space_id, type, name) DO UPDATE SET
            tags = excluded.tags, obj = excluded.obj, revision = revision + 1, updated_at = excluded.updated_at`)
            .run(randomUUID(), profileId, spaceId, type, name, tags, obj, now);
          return db.prepare("SELECT * FROM profile_entities WHERE profile_id = ? AND space_id = ? AND type = ? AND name = ?")
            .get(profileId, spaceId, type, name);
        });
      },
      updateEntity(id, profileId, { tags, obj }, now) {
        return transaction(() => {
          const changed = db.prepare(`UPDATE profile_entities SET tags = ?, obj = ?, revision = revision + 1, updated_at = ?
            WHERE id = ? AND profile_id = ?`).run(tags, obj, now, id, profileId).changes;
          return changed ? db.prepare("SELECT * FROM profile_entities WHERE id = ?").get(id) : undefined;
        });
      },
      deleteEntity: (id, profileId) => db.prepare("DELETE FROM profile_entities WHERE id = ? AND profile_id = ?")
        .run(id, profileId).changes !== 0,
      setAttachmentsUnlocked: (accountId, unlocked) =>
        db.prepare("UPDATE accounts SET attachments_unlocked = ? WHERE id = ?").run(unlocked ? 1 : 0, accountId).changes !== 0,
      addPlayerFlags: (accountId, matchId, now, details) =>
        db.prepare("INSERT OR REPLACE INTO player_flags (account_id, match_id, created_at, details) VALUES (?, ?, ?, ?)")
          .run(accountId, matchId, now, details),
      clearPlayerFlags: (accountId, matchId = null) => matchId
        ? db.prepare("DELETE FROM player_flags WHERE account_id = ? AND match_id = ?").run(accountId, matchId).changes
        : db.prepare("DELETE FROM player_flags WHERE account_id = ?").run(accountId).changes,
      clearFlyingOnlyFlags() {
        const rows = db.prepare("SELECT account_id, match_id, details FROM player_flags").all();
        let removed = 0;
        let updated = 0;
        transaction(() => {
          const del = db.prepare("DELETE FROM player_flags WHERE account_id = ? AND match_id = ?");
          const upd = db.prepare("UPDATE player_flags SET details = ? WHERE account_id = ? AND match_id = ?");
          for (const row of rows) {
            let parsed;
            try { parsed = JSON.parse(row.details); } catch { continue; }
            if (!Array.isArray(parsed?.flags)) continue;
            const kept = parsed.flags.filter((f) => f && f.kind !== "flying");
            if (kept.length === parsed.flags.length) continue;
            if (kept.length === 0) {
              del.run(row.account_id, row.match_id);
              removed += 1;
            } else {
              upd.run(JSON.stringify({ ...parsed, flags: kept }), row.account_id, row.match_id);
              updated += 1;
            }
          }
        });
        return { removed, updated };
      },
      playerFlags: accountId => db.prepare(`SELECT match_id, created_at, details FROM player_flags
        WHERE account_id = ? ORDER BY created_at DESC LIMIT 20`).all(accountId),
      listAccounts: () => db.prepare(`SELECT a.id, a.username, a.kind, a.banned, a.central_banned, a.chat_banned_until, a.attachments_unlocked, l.discord_id,
          (SELECT COUNT(*) FROM player_flags f WHERE f.account_id = a.id) AS flagged_matches,
          COALESCE((SELECT SUM(CAST(json_extract(f.details, '$.kills') AS INTEGER)) FROM player_flags f WHERE f.account_id = a.id), 0) AS flagged_kills,
          COALESCE((SELECT SUM(CAST(json_extract(f.details, '$.deaths') AS INTEGER)) FROM player_flags f WHERE f.account_id = a.id), 0) AS flagged_deaths,
          COALESCE((SELECT MAX(f.created_at) FROM player_flags f WHERE f.account_id = a.id), 0) AS last_flagged_at
        FROM accounts a LEFT JOIN discord_links l ON l.account_id = a.id ORDER BY a.username_key`).all(),
      inventory: profileId => db.prepare("SELECT store_uid, quantity FROM inventory WHERE profile_id = ?").all(profileId),
      boosters(profileId) {
        const remaining = [0, 0];
        for (const row of db.prepare("SELECT kind, remaining_ms FROM boosters WHERE profile_id = ?").all(profileId))
          remaining[row.kind - 2] = row.remaining_ms;
        return remaining;
      },
      spentBoosterStock: profileId => db.prepare("SELECT store_uid FROM booster_stock_used WHERE profile_id = ?").all(profileId),
      activateBooster(profileId, store, kind, durationMs, everyoneOwns) {
        transaction(() => {
          const stock = db.prepare("SELECT quantity FROM inventory WHERE profile_id = ? AND store_uid = ?").get(profileId, store);
          if (stock) {
            if (stock.quantity === 1)
              db.prepare("DELETE FROM inventory WHERE profile_id = ? AND store_uid = ?").run(profileId, store);
            else
              db.prepare("UPDATE inventory SET quantity = quantity - 1 WHERE profile_id = ? AND store_uid = ?").run(profileId, store);
          } else if (!everyoneOwns || db.prepare("SELECT 1 FROM booster_stock_used WHERE profile_id = ? AND store_uid = ?").get(profileId, store)) {
            throw new Error("The XP booster is not owned");
          }
          db.prepare("INSERT OR IGNORE INTO booster_stock_used (profile_id, store_uid) VALUES (?, ?)").run(profileId, store);
          db.prepare(`INSERT INTO boosters (profile_id, kind, remaining_ms) VALUES (?, ?, ?)
            ON CONFLICT (profile_id, kind) DO UPDATE SET remaining_ms = remaining_ms + excluded.remaining_ms`)
            .run(profileId, kind, durationMs);
        });
      },
      useBoosters(profileId, participation, weaponMs, factionMs) {
        transaction(() => {
          const inserted = db.prepare("INSERT OR IGNORE INTO booster_usage (profile_id, participation) VALUES (?, ?)")
            .run(profileId, participation).changes;
          if (!inserted) return;
          const deduct = db.prepare("UPDATE boosters SET remaining_ms = max(0, remaining_ms - ?) WHERE profile_id = ? AND kind = ?");
          if (weaponMs) deduct.run(weaponMs, profileId, 2);
          if (factionMs) deduct.run(factionMs, profileId, 3);
        });
      },
      grantItems(profileId, stores) {
        transaction(() => {
          const grant = db.prepare("INSERT OR IGNORE INTO inventory (profile_id, store_uid, quantity) VALUES (?, ?, 1)");
          for (const store of stores) grant.run(profileId, store);
        });
      },
      revokeItems(profileId, stores) {
        transaction(() => {
          const revoke = db.prepare("DELETE FROM inventory WHERE profile_id = ? AND store_uid = ?");
          for (const store of stores) revoke.run(profileId, store);
        });
      },
      rewardsProgress: profileId => db.prepare("SELECT track_id, xp FROM rewards_progress WHERE profile_id = ?").all(profileId),
      saveRewardsProgress(profileId, entries) {
        transaction(() => {
          const save = db.prepare(`INSERT INTO rewards_progress (profile_id, track_id, xp) VALUES (?, ?, ?)
            ON CONFLICT (profile_id, track_id) DO UPDATE SET xp = excluded.xp`);
          for (const [track, xp] of entries) save.run(profileId, track, xp);
        });
      },
      rewardsGranted: profileId => db.prepare("SELECT store_uid, quantity FROM rewards_granted WHERE profile_id = ?").all(profileId),
      /// Puts rewards in the inventory and remembers them. Stacking items add to the ones the player has.
      grantRewards(profileId, grants) {
        transaction(() => {
          const own = db.prepare("INSERT OR IGNORE INTO inventory (profile_id, store_uid, quantity) VALUES (?, ?, 1)");
          const stack = db.prepare(`INSERT INTO inventory (profile_id, store_uid, quantity) VALUES (?, ?, ?)
            ON CONFLICT (profile_id, store_uid) DO UPDATE SET quantity = quantity + excluded.quantity`);
          const remember = db.prepare(`INSERT INTO rewards_granted (profile_id, store_uid, quantity) VALUES (?, ?, ?)
            ON CONFLICT (profile_id, store_uid) DO UPDATE SET quantity = quantity + excluded.quantity`);
          for (const { store, stack: stacks, quantity } of grants) {
            if (stacks) stack.run(profileId, store, quantity);
            else own.run(profileId, store);
            remember.run(profileId, store, quantity);
          }
        });
      },
      /// Rewards given before, from a copy of the player's data; the inventory has its own.
      restoreRewardsGranted(profileId, entries) {
        transaction(() => {
          const save = db.prepare(`INSERT INTO rewards_granted (profile_id, store_uid, quantity) VALUES (?, ?, ?)
            ON CONFLICT (profile_id, store_uid) DO UPDATE SET quantity = excluded.quantity`);
          for (const [store, quantity] of entries) save.run(profileId, store, quantity);
        });
      },
      deleteRewards(profileId) {
        transaction(() => {
          for (const table of ["rewards_progress", "rewards_granted"]) db.prepare(`DELETE FROM ${table} WHERE profile_id = ?`).run(profileId);
        });
      },
      cosmetics: (profileId, build) => db.prepare("SELECT slot, item FROM cosmetics WHERE profile_id = ? AND build = ?")
        .all(profileId, build),
      equip: (profileId, build, slot, item) => db.prepare(`INSERT INTO cosmetics (profile_id, build, slot, item)
        VALUES (?, ?, ?, ?) ON CONFLICT (profile_id, build, slot) DO UPDATE SET item = excluded.item`)
        .run(profileId, build, slot, item),
      loadouts: (profileId, build) => db.prepare("SELECT slot, loadout FROM loadouts WHERE profile_id = ? AND build = ? ORDER BY slot")
        .all(profileId, build),
      challengeState: (profileId) => db.prepare("SELECT state FROM challenge_state WHERE profile_id = ?").get(profileId)?.state,
      saveChallengeState: (profileId, state) => db.prepare(`INSERT INTO challenge_state (profile_id, state) VALUES (?, ?)
        ON CONFLICT (profile_id) DO UPDATE SET state = excluded.state`).run(profileId, state),
      prestigeState: (profileId) => db.prepare("SELECT state FROM prestige_state WHERE profile_id = ?").get(profileId)?.state,
      savePrestigeState: (profileId, state) => db.prepare(`INSERT INTO prestige_state (profile_id, state) VALUES (?, ?)
        ON CONFLICT (profile_id) DO UPDATE SET state = excluded.state`).run(profileId, state),
      selectedLoadout: (profileId, build) => db.prepare("SELECT kind, value FROM selected_loadouts WHERE profile_id = ? AND build = ?")
        .get(profileId, build),
      selectLoadout: (profileId, build, kind, value) => db.prepare(`INSERT INTO selected_loadouts (profile_id, build, kind, value)
        VALUES (?, ?, ?, ?) ON CONFLICT (profile_id, build) DO UPDATE SET kind = excluded.kind, value = excluded.value`)
        .run(profileId, build, kind, value),
      customPlaylists: (profileId, build) => JSON.parse(db.prepare("SELECT playlists FROM custom_playlists WHERE profile_id = ? AND build = ?")
        .get(profileId, build)?.playlists ?? "[]"),
      selectPlaylists: (profileId, build, playlists) => db.prepare(`INSERT INTO custom_playlists (profile_id, build, playlists)
        VALUES (?, ?, ?) ON CONFLICT (profile_id, build) DO UPDATE SET playlists = excluded.playlists`)
        .run(profileId, build, JSON.stringify(playlists)),
      loadoutWeapon: (profileId, build, slot, role, item) => db.prepare(`SELECT configuration FROM loadout_weapons
        WHERE profile_id = ? AND build = ? AND slot = ? AND role = ? AND item = ?`)
        .get(profileId, build, slot, role, item)?.configuration,
      saveLoadout(profileId, build, slot, loadout) {
        const entry = JSON.parse(loadout);
        return transaction(() => {
          db.prepare(`INSERT INTO loadouts (profile_id, build, slot, loadout)
            VALUES (?, ?, ?, ?) ON CONFLICT (profile_id, build, slot) DO UPDATE SET loadout = excluded.loadout`)
            .run(profileId, build, slot, loadout);
          for (const role of ["primary", "secondary"]) {
            const weapon = entry.loadout[role];
            if (weapon.item === "00000000000000000000000000000000") continue;
            const key = [profileId, build, slot, role];
            const exists = db.prepare(`SELECT 1 FROM loadout_weapons
              WHERE profile_id = ? AND build = ? AND slot = ? AND role = ? AND item = ?`).get(...key, weapon.item);
            if (!exists && db.prepare(`SELECT count(*) AS count FROM loadout_weapons
              WHERE profile_id = ? AND build = ? AND slot = ? AND role = ?`).get(...key).count >= MAX_WEAPON_SETUPS)
              throw new Error("too many saved weapon setups in this loadout slot");
            db.prepare(`INSERT INTO loadout_weapons (profile_id, build, slot, role, item, configuration)
              VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (profile_id, build, slot, role, item)
              DO UPDATE SET configuration = excluded.configuration`).run(...key, weapon.item, JSON.stringify(weapon));
          }
        });
      },
      progression: (profileId) => db.prepare("SELECT * FROM player_progression WHERE profile_id = ?").get(profileId),
      saveProgression(profileId, row) {
        db.prepare(`INSERT INTO player_progression (
            profile_id, xp, level, prestige_xp, prestige_level, matches_played, wins, losses,
            kills, deaths, assists, score, damage, playtime_seconds, mmr, faction_playtime, stat_history
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
          ON CONFLICT (profile_id) DO UPDATE SET
            xp = excluded.xp, level = excluded.level, prestige_xp = excluded.prestige_xp,
            prestige_level = excluded.prestige_level, matches_played = excluded.matches_played,
            wins = excluded.wins, losses = excluded.losses, kills = excluded.kills,
            deaths = excluded.deaths, assists = excluded.assists, score = excluded.score,
            damage = excluded.damage, playtime_seconds = excluded.playtime_seconds,
            mmr = excluded.mmr, faction_playtime = excluded.faction_playtime,
            stat_history = excluded.stat_history`).run(
          profileId, row.xp, row.level, row.prestige_xp, row.prestige_level,
          row.matches_played, row.wins, row.losses, row.kills, row.deaths,
          row.assists, row.score, row.damage, row.playtime_seconds, row.mmr,
          row.faction_playtime, row.stat_history,
        );
      },
      weaponProgressions: (profileId) => db.prepare(
        "SELECT weapon_uid, xp, level FROM weapon_progression WHERE profile_id = ? ORDER BY weapon_uid"
      ).all(profileId),
      saveWeaponProgressions(profileId, entries) {
        transaction(() => {
          const stmt = db.prepare(`INSERT INTO weapon_progression (profile_id, weapon_uid, xp, level)
            VALUES (?, ?, ?, ?) ON CONFLICT (profile_id, weapon_uid) DO UPDATE SET
            xp = excluded.xp, level = excluded.level`);
          for (const entry of entries) stmt.run(profileId, entry.weapon_uid, entry.xp, entry.level);
        });
      },
      playerStats: (profileId) => db.prepare(
        "SELECT stat_uid, value FROM player_stats WHERE profile_id = ? ORDER BY stat_uid"
      ).all(profileId),
      savePlayerStats(profileId, entries) {
        transaction(() => {
          const stmt = db.prepare(`INSERT INTO player_stats (profile_id, stat_uid, value)
            VALUES (?, ?, ?) ON CONFLICT (profile_id, stat_uid) DO UPDATE SET value = excluded.value`);
          for (const [statUid, value] of entries) stmt.run(profileId, statUid, value);
        });
      },
      lastMatchResult: (profileId) => db.prepare(
        "SELECT result_json, updated_at FROM last_match_results WHERE profile_id = ?"
      ).get(profileId),
      saveLastMatchResult(profileId, resultJson, now) {
        db.prepare(`INSERT INTO last_match_results (profile_id, result_json, updated_at)
          VALUES (?, ?, ?) ON CONFLICT (profile_id) DO UPDATE SET
          result_json = excluded.result_json, updated_at = excluded.updated_at`)
          .run(profileId, resultJson, now);
      },
      deleteWeaponProgression(profileId, weaponUid = null) {
        if (weaponUid) {
          db.prepare("DELETE FROM weapon_progression WHERE profile_id = ? AND weapon_uid = ?").run(profileId, weaponUid);
        } else {
          db.prepare("DELETE FROM weapon_progression WHERE profile_id = ?").run(profileId);
        }
      },
      deletePlayerStats(profileId) {
        db.prepare("DELETE FROM player_stats WHERE profile_id = ?").run(profileId);
      },
      deleteLastMatchResult(profileId) {
        db.prepare("DELETE FROM last_match_results WHERE profile_id = ?").run(profileId);
      },
      deleteProgression(profileId) {
        transaction(() => {
          for (const table of ["player_progression", "weapon_progression", "player_stats", "last_match_results", "challenge_state", "prestige_state", "rewards_progress", "rewards_granted"])
            db.prepare(`DELETE FROM ${table} WHERE profile_id = ?`).run(profileId);
        });
      },
      resetPlayer(profileId) {
        transaction(() => {
          for (const table of [
            "inventory", "booster_stock_used", "boosters", "booster_usage", "cosmetics", "loadouts", "loadout_weapons", "selected_loadouts", "custom_playlists",
            "player_progression", "weapon_progression", "player_stats", "last_match_results", "challenge_state", "prestige_state", "rewards_progress", "rewards_granted",
          ])
            db.prepare(`DELETE FROM ${table} WHERE profile_id = ?`).run(profileId);
          db.prepare("UPDATE accounts SET attachments_unlocked = 0 WHERE id = ?").run(profileId);
        });
      },
      deleteAccount(accountId) {
        transaction(() => {
          for (const table of [
            "inventory", "booster_stock_used", "boosters", "booster_usage", "cosmetics", "loadouts", "loadout_weapons", "selected_loadouts", "custom_playlists", "profile_entities",
            "player_progression", "weapon_progression", "player_stats", "last_match_results", "challenge_state", "prestige_state", "rewards_progress", "rewards_granted",
          ])
            db.prepare(`DELETE FROM ${table} WHERE profile_id = ?`).run(accountId);
          db.prepare("DELETE FROM sessions WHERE user_id = ?").run(accountId);
          db.prepare("DELETE FROM accounts WHERE id = ?").run(accountId);
        });
      },
      close: () => db.close(),
    });
  } catch (error) { db.close(); throw error; }
}
