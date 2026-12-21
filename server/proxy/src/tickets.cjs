"use strict";
// Tickets shared with the game server (server/gameserver/src/tickets.rs):
// xdr.<purpose>.<appBuildId>.<expiry>.<nonce>.<binding>.<profile>.<name>.<hmac>; the binding is
// the SHA-256 of the login token, profile and name (hex UTF-8) identify the verified player and
// stay empty in the game server's matchmaking tokens, the HMAC-SHA256 key is XD_MATCHMAKING_KEY.
const { createHash, createHmac, randomBytes, timingSafeEqual } = require("node:crypto");

const PROFILE = /^(?:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})?$/u;
// Player names are at most 64 UTF-8 bytes (server/backend/src/auth/service.js).
const NAME = /^(?:[0-9a-f]{2}){0,64}$/u;

function ticketKey(value) {
  if (!/^[a-f0-9]{64}$/u.test(value || "")) throw Error("Missing internal matchmaking key; start the server with Start-Server.bat");
  return Buffer.from(value, "hex");
}

function binding(authentication) {
  return createHash("sha256").update(authentication).digest("hex");
}

/// The player fields of a verified login's claims.
function ticketPlayer(claims) {
  return { profile: claims.profileId, name: claims.nameOnPlatform };
}

function issueTicket(key, purpose, build, authentication, player = { profile: "", name: "" }, now = Math.floor(Date.now() / 1000)) {
  const name = Buffer.from(player.name, "utf8").toString("hex");
  if (!PROFILE.test(player.profile) || !NAME.test(name)) throw Error("Invalid ticket player");
  const payload = `xdr.${purpose}.${build}.${now + 3600}.${randomBytes(16).toString("hex")}.${binding(authentication)}` +
    `.${player.profile}.${name}`;
  return `${payload}.${createHmac("sha256", key).update(payload).digest("hex")}`;
}

function verifyTicket(key, ticket, purpose, build, authentication, now = Math.floor(Date.now() / 1000)) {
  const parts = String(ticket).split(".");
  if (parts.length !== 9 || parts[0] !== "xdr" || parts[1] !== purpose || parts[2] !== build ||
      !/^\d{10}$/u.test(parts[3]) || !/^[a-f0-9]{32}$/u.test(parts[4]) ||
      !/^[a-f0-9]{64}$/u.test(parts[5]) || !PROFILE.test(parts[6]) || !NAME.test(parts[7]) ||
      !/^[a-f0-9]{64}$/u.test(parts[8])) return false;
  const expiry = Number(parts[3]);
  if (expiry <= now || expiry > now + 3600 || parts[5] !== binding(authentication)) return false;
  return timingSafeEqual(Buffer.from(parts[8], "hex"),
    createHmac("sha256", key).update(parts.slice(0, 8).join(".")).digest());
}

/// A valid ticket's purpose and player, for a service that accepts several purposes; null otherwise.
function openTicket(key, ticket, build, authentication, now) {
  const parts = String(ticket).split(".");
  if (!verifyTicket(key, ticket, parts[1], build, authentication, now)) return null;
  return { purpose: parts[1], profile: parts[6], name: Buffer.from(parts[7], "hex").toString("utf8") };
}

module.exports = { openTicket, ticketKey, ticketPlayer, issueTicket, verifyTicket };
