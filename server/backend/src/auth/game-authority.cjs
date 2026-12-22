const path = require("node:path");
const { DatabaseSync } = require("node:sqlite");
const { createPublicKey } = require("node:crypto");
const { verifyTicket } = require("./tickets.cjs");
const { parseAllowedBuilds } = require("../build-policy.cjs");
const { balanceRating } = require("../skill-rating.cjs");
const { APP_ID } = require("../ubi.cjs");

function createGameAuthority(directory, now = () => Math.floor(Date.now() / 1000)) {
  let db;
  let publicPem, publicKey;
  /// A valid ticket's claims with its live account, session and the server's settings; null otherwise.
  function open(ticket, audience) {
    db ??= new DatabaseSync(path.join(directory, "accounts.sqlite"), { readOnly: true });
    const values = Object.fromEntries(db.prepare(
      "SELECT name, value FROM settings WHERE name IN ('public_key', 'server_id', 'auth_mode', 'auth_epoch', 'allowed_builds')"
    ).all().map(row => [row.name, row.value]));
    if (values.public_key !== publicPem) {
      publicKey = createPublicKey(values.public_key);
      publicPem = values.public_key;
    }
    const time = now();
    const claims = verifyTicket(ticket, publicKey, audience, time);
    if (!claims || claims.serverId !== values.server_id || claims.mode !== values.auth_mode ||
        claims.epoch !== Number(values.auth_epoch)) return null;
    const account = db.prepare(`SELECT a.id, a.username, a.kind, s.created_at, s.expires_at, s.epoch
      FROM sessions s JOIN accounts a ON a.id = s.user_id
      WHERE s.id = ? AND s.revoked_at IS NULL AND s.expires_at > ? AND a.banned = 0`).get(claims.sid, time);
    if (!account || account.id !== claims.sub || account.kind !== (values.auth_mode === "open" ? "open" : "account") ||
        account.epoch !== claims.epoch || claims.iat < account.created_at || claims.exp > account.expires_at) return null;
    return { claims, account };
  }
  const allowedBuilds = () => parseAllowedBuilds(db.prepare("SELECT value FROM settings WHERE name = 'allowed_builds'").get()?.value ?? "all");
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
      db ??= new DatabaseSync(path.join(directory, "accounts.sqlite"), { readOnly: true });
      const row = db.prepare(`SELECT roster FROM party_rosters WHERE build = ? AND deadline > ? AND ${match}`)
        .get(build, now() * 1000, ...values);
      return row ? JSON.parse(row.roster) : null;
    } catch { return null; }
  }
  /// The skill rating to balance teams by.
  function rating(profile) {
    let row;
    try {
      db ??= new DatabaseSync(path.join(directory, "accounts.sqlite"), { readOnly: true });
      row = db.prepare("SELECT kills, deaths, score, damage, playtime_seconds, mmr FROM player_progression WHERE profile_id = ?").get(profile);
    } catch { /* A newcomer's, as for a player without matches. */ }
    return balanceRating(row);
  }
  return {
    verify,
    rating,
    verifyAccess,
    allowsBuild,
    party: (id, build) => readParty(build, "(id = ? OR group_id = ?)", id, id),
    playerParty: (profile, build) => readParty(build, `json_array_length(roster, '$.members') > 1
      AND EXISTS (SELECT 1 FROM json_each(roster, '$.members') WHERE value = ?)`, profile),
    close() { db?.close(); db = undefined; },
  };
}

module.exports = { createGameAuthority };
