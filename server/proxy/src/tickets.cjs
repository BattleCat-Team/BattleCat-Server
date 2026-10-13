"use strict";
// Tickets shared with the game server (server/gameserver/src/tickets.rs):
// xdr.<purpose>.<appBuildId>.<expiry>.<nonce>.<binding>.<hmac>; the binding is the SHA-256
// of the login token, the HMAC-SHA256 key is XD_MATCHMAKING_KEY.
const { createHash, createHmac, randomBytes, timingSafeEqual } = require("node:crypto");

function ticketKey(value) {
  if (!/^[a-f0-9]{64}$/u.test(value || "")) throw Error("Missing internal matchmaking key; start the server with Start-Server.bat");
  return Buffer.from(value, "hex");
}

function binding(authentication) {
  return createHash("sha256").update(authentication).digest("hex");
}

function issueTicket(key, purpose, build, authentication, now = Math.floor(Date.now() / 1000)) {
  const payload = `xdr.${purpose}.${build}.${now + 3600}.${randomBytes(16).toString("hex")}.${binding(authentication)}`;
  return `${payload}.${createHmac("sha256", key).update(payload).digest("hex")}`;
}

function verifyTicket(key, ticket, purpose, build, authentication, now = Math.floor(Date.now() / 1000)) {
  const parts = String(ticket).split(".");
  if (parts.length !== 7 || parts[0] !== "xdr" || parts[1] !== purpose || parts[2] !== build ||
      !/^\d{10}$/u.test(parts[3]) || !/^[a-f0-9]{32}$/u.test(parts[4]) ||
      !/^[a-f0-9]{64}$/u.test(parts[5]) || !/^[a-f0-9]{64}$/u.test(parts[6])) return false;
  const expiry = Number(parts[3]);
  if (expiry <= now || expiry > now + 3600 || parts[5] !== binding(authentication)) return false;
  return timingSafeEqual(Buffer.from(parts[6], "hex"),
    createHmac("sha256", key).update(parts.slice(0, 6).join(".")).digest());
}

module.exports = { ticketKey, issueTicket, verifyTicket };
