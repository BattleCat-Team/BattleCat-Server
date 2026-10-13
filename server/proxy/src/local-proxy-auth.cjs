"use strict";
const { randomBytes } = require("node:crypto");
const APP_ID = "66333333-e688-4d1f-b693-39267e890df2";
const PROFILE_PROCESS_GUID = "c0d3c0d3-c0d3-c0d3-c0d3-000000000001";
function varint(value) {
  if (!Number.isSafeInteger(value) || value < 0) throw Error("Invalid integer");
  const out = [];
  do {
    const b = value % 128;
    value = Math.floor(value / 128);
    out.push(b | (value ? 128 : 0));
  } while (value);
  return Buffer.from(out);
}
function string(value) {
  const b = Buffer.from(value);
  return Buffer.concat([varint(b.length), b]);
}
function packet(opcode, body) {
  const b = Buffer.concat([varint(opcode), body]);
  return Buffer.concat([varint(b.length * 2), b]);
}
class Reader {
  constructor(data) {
    this.data = data;
    this.offset = 0;
  }
  number(max = 0xffffffff) {
    let value = 0;
    for (let n = 0; n < 8; n++) {
      if (this.offset >= this.data.length) throw Error("Truncated integer");
      const b = this.data[this.offset++];
      value += (b & 127) * 2 ** (7 * n);
      if (!Number.isSafeInteger(value) || value > max)
        throw Error("Integer bounds");
      if (!(b & 128)) return value;
    }
    throw Error("Overlong integer");
  }
  bytes(n) {
    if (n < 0 || this.offset + n > this.data.length)
      throw Error("Truncated bytes");
    const b = this.data.subarray(this.offset, this.offset + n);
    this.offset += n;
    return b;
  }
  string(max) {
    return this.bytes(this.number(max)).toString("utf8");
  }
  done() {
    if (this.offset !== this.data.length) throw Error("Trailing bytes");
  }
}
function verifyLocalTicket(ticket, nowSeconds = Math.floor(Date.now() / 1000)) {
  // Accepts only our synthetic bootstrap tickets; does not validate Ubisoft credentials.
  const parts = ticket.split(".");
  if (
    parts.length !== 3 ||
    parts[2] !==
      Buffer.from("xdefiantrevival-session-sig").toString("base64url")
  )
    throw Error("Ticket issuer signature mismatch");
  let header, claims;
  try {
    header = JSON.parse(Buffer.from(parts[0], "base64url"));
    claims = JSON.parse(Buffer.from(parts[1], "base64url"));
  } catch {
    throw Error("Invalid ticket JSON");
  }
  if (
    header.alg !== "RS256" ||
    claims.iss !== "public-ubiservices" ||
    claims.appId !== APP_ID ||
    claims.platformType !== "uplay" ||
    !Number.isSafeInteger(claims.exp) ||
    claims.exp <= nowSeconds ||
    !Number.isSafeInteger(claims.nbf) ||
    claims.nbf > nowSeconds
  )
    throw Error("Invalid local session claims");
  for (const key of ["userId", "profileId", "sessionId"])
    if (
      typeof claims[key] !== "string" ||
      !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(claims[key])
    )
      throw Error("Invalid local identity");
  if (
    typeof claims.nameOnPlatform !== "string" ||
    Buffer.byteLength(claims.nameOnPlatform) >= 64
  )
    throw Error("Invalid local name");
  if (
    claims.appBuildId !== undefined &&
    (typeof claims.appBuildId !== "string" ||
      !/^[A-Za-z0-9_.-]{1,64}$/u.test(claims.appBuildId))
  )
    throw Error("Invalid client build");
  return claims;
}
function parseLogin(body, verify = verifyLocalTicket) {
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
  const remaining = Math.min(3600, claims.exp - Math.floor(Date.now() / 1000));
  if (remaining <= 0) throw Error("Expired game session");
  const token = () => {
    const value = randomBytes(32).toString("base64url");
    if (issuedTokens) {
      const now = Date.now();
      for (const [key, session] of issuedTokens)
        if (!session || session.expires <= now) issuedTokens.delete(key);
      if (issuedTokens.size >= tokenLimit) throw Error("Session token limit");
      const expires = Math.min(now + 3600000, claims.exp * 1000);
      issuedTokens.set(value, { claims, get expires() { return !verify || verify(login.ticket) ? expires : 0; } });
    }
    return Buffer.concat([string(value), varint(remaining), varint(0), varint(0)]);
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
      // The second typed ID routes profile requests to process_guid.
      varint(0),
      token(),
      uid(claims.userId),
      uid(PROFILE_PROCESS_GUID),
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
module.exports = {
  Reader,
  varint,
  string,
  packet,
  verifyLocalTicket,
  parseLogin,
  authResponse,
  PROFILE_PROCESS_GUID,
};
