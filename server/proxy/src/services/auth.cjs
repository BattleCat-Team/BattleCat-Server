"use strict";
// Auth exchanges the game ticket for tokens used by the other service channels.
const { createHmac } = require("node:crypto");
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
/// `address` is where the player logs in from; login-tokens.cjs can hold the login to it.
function authResponse(login, issuedTokens, key, tokenLimit = 32, verify, address) {
  if (!Number.isSafeInteger(tokenLimit) || tokenLimit < 1 || tokenLimit > 40000) throw Error("Invalid session token limit");
  const { claims } = login;
  if (!Number.isSafeInteger(claims.exp)) throw Error("Invalid game session expiry");
  const now = Date.now();
  const expires = claims.exp * 1000;
  if (expires <= now) throw Error("Expired game session");

  // A game world keeps the login binding of its original join when the proxy reconnects.
  const identity = JSON.stringify([claims.userId, claims.sessionId, claims.gameSessionId, claims.appBuildId]);
  const token = role => createHmac("sha256", key).update("proxy-login:" + role + ":" + identity).digest("base64url");
  const authentication = token("authentication"), service = token("service");
  const previous = issuedTokens.get(authentication);
  for (const [value, session] of issuedTokens) {
    if (session.expires <= now ||
        (session.claims.userId === claims.userId && session.claims.gameSessionId !== claims.gameSessionId))
      issuedTokens.delete(value);
  }
  const needed = Number(!issuedTokens.has(authentication)) + Number(!issuedTokens.has(service));
  if (issuedTokens.size + needed > tokenLimit) throw Error("Session token limit");
  const session = previous ?? {
    claims, ticket: login.ticket,
    get expires() { return !verify || verify(this.ticket) ? this.claims.exp * 1000 : 0; },
  };
  if (session.expires <= expires) {
    session.claims = claims;
    session.ticket = login.ticket;
  }
  session.address = address;
  issuedTokens.set(authentication, session);
  issuedTokens.set(service, session);
  // Avoid a forced proxy re-login before the backend session needs renewal.
  const remaining = session.claims.exp - Math.floor(now / 1000);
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
      lease(authentication, remaining),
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
      lease(service, remaining),
    ]),
  );
}
module.exports = { parseLogin, authResponse };
