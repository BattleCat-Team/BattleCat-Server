const path = require("node:path");
const { DatabaseSync } = require("node:sqlite");
const { createPublicKey } = require("node:crypto");
const { verifyTicket } = require("./tickets.cjs");
const { parseAllowedBuilds } = require("../build-policy.cjs");
const { APP_ID } = require("../ubi.cjs");

function createGameAuthority(directory, now = () => Math.floor(Date.now() / 1000)) {
  let db;
  let publicPem, publicKey;
  function verify(ticket) {
    try {
      db ??= new DatabaseSync(path.join(directory, "accounts.sqlite"), { readOnly: true });
      const values = Object.fromEntries(db.prepare(
        "SELECT name, value FROM settings WHERE name IN ('public_key', 'server_id', 'auth_mode', 'auth_epoch', 'allowed_builds')"
      ).all().map(row => [row.name, row.value]));
      if (values.public_key !== publicPem) {
        publicKey = createPublicKey(values.public_key);
        publicPem = values.public_key;
      }
      const time = now();
      const claims = verifyTicket(ticket, publicKey, "revival-game", time);
      if (!claims || claims.serverId !== values.server_id || claims.mode !== values.auth_mode ||
          claims.epoch !== Number(values.auth_epoch) ||
          !parseAllowedBuilds(values.allowed_builds ?? "all").includes(claims.appBuildId)) return null;
      const account = db.prepare(`SELECT a.id, a.username, a.kind, s.created_at, s.expires_at, s.epoch
        FROM sessions s JOIN accounts a ON a.id = s.user_id
        WHERE s.id = ? AND s.revoked_at IS NULL AND s.expires_at > ? AND a.banned = 0`).get(claims.sid, time);
      if (!account || account.id !== claims.sub || account.id !== claims.userId || account.id !== claims.profileId ||
          claims.sessionId !== claims.sid || claims.nameOnPlatform !== account.username ||
          account.kind !== (values.auth_mode === "open" ? "open" : "account") || account.epoch !== claims.epoch ||
          claims.iat < account.created_at || claims.exp > account.expires_at ||
          !["main_1963", "s02_65"].includes(claims.appBuildId) ||
          claims.appId !== APP_ID || claims.platformType !== "uplay") return null;
      return claims;
    } catch { return null; }
  }
  return { verify, close() { db?.close(); db = undefined; } };
}

module.exports = { createGameAuthority };
