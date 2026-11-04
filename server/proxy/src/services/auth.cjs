"use strict";
// Auth exchanges the game ticket for tokens used by the other service channels.
const { randomBytes } = require("node:crypto");
const { Reader, varint, string, lease, packet } = require("../wire.cjs");

function parseLogin(body, verify) {
  const r = new Reader(body),
    ticket = r.string(4096),
    permissions = r.bytes(9);
  for (const b of permissions)
    if (b > 1) throw Error("Invalid permission boolean");
  const count = r.number(24),
    locales = [];
  for (let n = 0; n < count; n++) locales.push(r.string(7));
  const locale = r.string(4),
    country = r.string(4);
  r.done();
  const claims = verify(ticket);
  if (!claims) throw Error("Invalid game session");
  return {
    ticket,
    permissions,
    locales,
    locale,
    country,
    claims,
  };
}
function authResponse(login, issuedTokens, tokenLimit = 32, verify) {
  if (!Number.isSafeInteger(tokenLimit) || tokenLimit < 1 || tokenLimit > 40000) throw Error("Invalid session token limit");
  const { claims } = login;
  if (!Number.isSafeInteger(claims.exp)) throw Error("Invalid game session expiry");
  // The client logs in again shortly before this lease ends, and its server_list client does not
  // survive that new login, so the lease runs until the backend session ends.
  const remaining = claims.exp - Math.floor(Date.now() / 1000);
  if (remaining <= 0) throw Error("Expired game session");
  const token = () => {
    const value = randomBytes(32).toString("base64url");
    if (issuedTokens) {
      const now = Date.now();
      // A newer game start of the same player replaces the tokens of its previous one.
      for (const [key, session] of issuedTokens)
        if (!session || session.expires <= now ||
            (session.claims.userId === claims.userId && session.claims.gameSessionId !== claims.gameSessionId))
          issuedTokens.delete(key);
      if (issuedTokens.size >= tokenLimit) throw Error("Session token limit");
      const expires = claims.exp * 1000;
      issuedTokens.set(value, { claims, get expires() { return !verify || verify(login.ticket) ? expires : 0; } });
    }
    return lease(value, remaining);
  };
  const uid = (value) =>
    Buffer.concat([
      varint(2),
      varint(Buffer.byteLength(value)),
      Buffer.from(value),
    ]);
  // Wire field order follows the native login parser; token lifetime is in seconds.
  return packet(
    1,
    Buffer.concat([
      // Account and platform identity; a Uplay player's are both the user ID. The client uses the
      // second as its own player identity, as party owner and matchmaking participant.
      varint(0),
      token(),
      uid(claims.userId),
      uid(claims.userId),
      ...[
        claims.userId,
        claims.profileId,
        claims.nameOnPlatform,
        claims.sessionId,
        "",
      ].map(string),
      Buffer.from([0, 0, 0, 0, 0]),
      ...[0, 0, 0].flatMap(() => [varint(0), string("")]),
      login.permissions,
      varint(login.locales.length),
      ...login.locales.map(string),
      token(),
    ]),
  );
}
module.exports = { parseLogin, authResponse };
