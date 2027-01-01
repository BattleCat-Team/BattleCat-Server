const path = require("node:path");
const { DatabaseSync } = require("node:sqlite");
const { createPublicKey } = require("node:crypto");
const { verifyTicket } = require("./tickets.cjs");
const { parseAllowedBuilds } = require("../build-policy.cjs");
const { balanceRating } = require("../skill-rating.cjs");
const { APP_ID } = require("../ubi.cjs");

function createGameAuthority(directory, now = () => Math.floor(Date.now() / 1000)) {
  let db, stmtSettings, stmtAccount, stmtAllowed, stmtRating;
  let publicPem, publicKey;
  // Cache verified RSA ticket signatures (immutable claims); session revocation/ban is always checked live.
  const verifiedTickets = new Map();
  function ensureDb() {
    if (db) return db;
    db = new DatabaseSync(path.join(directory, "accounts.sqlite"), { readOnly: true });
    try { db.exec("PRAGMA busy_timeout = 5000;"); } catch { /* read-only busy_timeout best-effort */ }
    stmtSettings = db.prepare("SELECT name, value FROM settings WHERE name IN ('public_key', 'server_id', 'auth_mode', 'auth_epoch', 'allowed_builds')");
    stmtAccount = db.prepare(`SELECT a.id, a.username, a.kind, s.created_at, s.expires_at, s.epoch
      FROM sessions s JOIN accounts a ON a.id = s.user_id
      WHERE s.id = ? AND s.revoked_at IS NULL AND s.expires_at > ? AND a.banned = 0`);
    stmtAllowed = db.prepare("SELECT value FROM settings WHERE name = 'allowed_builds'");
    stmtRating = db.prepare("SELECT kills, deaths, score, damage, playtime_seconds, mmr FROM player_progression WHERE profile_id = ?");
    return db;
  }
  /// A valid ticket's claims with its live account, session and the server's settings; null otherwise.
  function open(ticket, audience) {
    ensureDb();
    const values = Object.fromEntries(stmtSettings.all().map(row => [row.name, row.value]));
    if (values.public_key !== publicPem) {
      publicKey = createPublicKey(values.public_key);
      publicPem = values.public_key;
      verifiedTickets.clear();
    }
    const time = now();
    const cacheKey = `${audience}:${ticket}`;
    let claims = verifiedTickets.get(cacheKey);
    if (claims) {
      if (claims.nbf > time || claims.exp <= time) { verifiedTickets.delete(cacheKey); claims = null; }
    } else {
      claims = verifyTicket(ticket, publicKey, audience, time);
      if (claims) {
        if (verifiedTickets.size >= 8192) verifiedTickets.delete(verifiedTickets.keys().next().value);
        verifiedTickets.set(cacheKey, claims);
      }
    }
    if (!claims || claims.serverId !== values.server_id || claims.mode !== values.auth_mode ||
        claims.epoch !== Number(values.auth_epoch)) return null;
    const account = stmtAccount.get(claims.sid, time);
    if (!account || account.id !== claims.sub || account.kind !== (values.auth_mode === "open" ? "open" : "account") ||
        account.epoch !== claims.epoch || claims.iat < account.created_at || claims.exp > account.expires_at) return null;
    return { claims, account };
  }
  const allowedBuilds = () => {
    ensureDb();
    return parseAllowedBuilds(stmtAllowed.get()?.value ?? "all");
  };
  function verify(ticket) {
    try {
      const opened = open(ticket, "revival-game");
      if (!opened) return null;
      const { claims, account } = opened;
      if (!allowedBuilds().includes(claims.appBuildId) || account.id !== claims.userId || account.id !== claims.profileId ||
          claims.sessionId !== claims.sid || typeof claims.gameSessionId !== "string" ||
          claims.nameOnPlatform !== account.username ||
          claims.appId !== APP_ID || claims.platformType !== "uplay") return null;
      return claims;
    } catch { return null; }
  }
  /// The player a launcher session belongs to, for the control link of their PC.
  function verifyAccess(token) {
    try {
      const opened = open(token, "revival-api");
      return opened && { profile: opened.account.id, name: opened.account.username };
    } catch { return null; }
  }
  function allowsBuild(build) {
    try { return allowedBuilds().includes(build); } catch { return false; }
  }
  function readParty(build, match, ...values) {
    try {
      ensureDb();
      const row = db.prepare(`SELECT roster FROM party_rosters WHERE build = ? AND deadline > ? AND ${match}`)
        .get(build, now() * 1000, ...values);
      return row ? JSON.parse(row.roster) : null;
    } catch { return null; }
  }
  /// When the player's chat ban ends, in Unix seconds; 0 without one.
  function chatBannedUntil(profile) {
    try {
      const until = ensureDb().prepare("SELECT chat_banned_until FROM accounts WHERE id = ?").get(profile)?.chat_banned_until ?? 0;
      return until > now() ? until : 0;
    } catch { return 0; }
  }
  /// The skill rating to balance teams by.
  function rating(profile) {
    let row;
    try {
      ensureDb();
      row = stmtRating.get(profile);
    } catch { /* A newcomer's, as for a player without matches. */ }
    return balanceRating(row);
  }
  return {
    verify,
    rating,
    chatBannedUntil,
    verifyAccess,
    allowsBuild,
    party: (id, build) => readParty(build, "(id = ? OR group_id = ?)", id, id),
    playerParty: (profile, build) => readParty(build, `json_array_length(roster, '$.members') > 1
      AND EXISTS (SELECT 1 FROM json_each(roster, '$.members') WHERE value = ?)`, profile),
    close() { db?.close(); db = undefined; },
  };
}

module.exports = { createGameAuthority };
