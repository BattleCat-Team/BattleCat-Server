"use strict";
// profile_client service: the player's game profile (GPID) and its profile grant.
const { randomBytes } = require("node:crypto");
const { Reader, varint, string, lease, packet, nativeUuid } = require("../wire.cjs");
const profiles = new Map();
// Empty or expired profile grants block both game-server join paths. The client keeps the grant
// from its login, so the grant lasts as long as the login session.
function profileToken(profile, expires, now = Date.now()) {
  if (!profile.token || profile.tokenExpires - now < 60000) {
    profile.token = randomBytes(32).toString("base64url");
    profile.tokenExpires = expires;
  }
  profile.tokenExpires = Math.max(profile.tokenExpires, expires);
  return {
    token: profile.token,
    remaining: Math.floor((profile.tokenExpires - now) / 1000),
  };
}
function isProfileToken(token, userId, now = Date.now()) {
  const profile = profiles.get(userId);
  return !!profile && profile.token === token && profile.tokenExpires > now;
}
// Descriptor order: GPID, uint, bool, uint64 x2, strings x2, bools x2, optional grant.
function descriptor(profile, expires) {
  const { token, remaining } = profileToken(profile, expires);
  return Buffer.concat([
    profile.id,
    varint(0),
    Buffer.from([profile.male]),
    varint(0),
    varint(0),
    string(""),
    string(""),
    Buffer.from([0, 0, 1]),
    lease(token, remaining),
  ]);
}
// Bind profile requests to tokens issued by local auth.
function handleProfile(opcode, body, channel, issuedTokens) {
  const r = new Reader(body);
  if (opcode === 0) {
    const token = r.string(1023),
      remaining = r.number(Number.MAX_SAFE_INTEGER),
      flags = r.number(),
      flags2 = r.number(),
      extra = r.number(Number.MAX_SAFE_INTEGER);
    r.done();
    const session = issuedTokens.get(token);
    if (!session || session.expires <= Date.now() || !remaining)
      throw Error("Invalid profile session");
    // Startup List and later Create must return the same local profile.
    const user = session.claims.userId;
    if (!profiles.has(user)) {
      if (profiles.size >= 1024) {
        const now = Date.now();
        for (const [key, entry] of profiles) {
          if (entry.tokenExpires && entry.tokenExpires <= now) profiles.delete(key);
        }
      }
      if (profiles.size >= 100_000) throw Error("Local profile count limit");
      profiles.set(user, { id: nativeUuid(session.claims.profileId), male: 1 });
    }
    channel.profileSession = session;
    channel.profile = profiles.get(user);
    return {
      event: "profile-hello-accepted",
      fields: { remaining, flags, flags2, extra },
    };
  }
  if (!channel.profileSession || channel.profileSession.expires <= Date.now())
    throw Error("Profile channel is unauthenticated");
  const profile = channel.profile;
  if (opcode === 1) {
    const requestId = r.number(),
      count = r.number(64),
      requested = [];
    for (let i = 0; i < count; i++) requested.push(r.bytes(16));
    r.done();
    // Both state flags and the short string are mandatory even for an empty profile.
    const entries =
      !count || requested.some((id) => id.equals(profile.id))
        ? [descriptor(profile, channel.profileSession.claims.exp * 1000)]
        : [];
    const response = packet(
      2,
      Buffer.concat([
        varint(requestId),
        Buffer.from([1, 0, 0, 0]),
        varint(0),
        string(""),
        varint(entries.length),
        ...entries,
      ]),
    );
    return {
      event: "profile-list-replied",
      fields: {
        requestId,
        requestedCount: count,
        profileCount: entries.length,
      },
      response,
    };
  }
  if (opcode === 5) {
    const requestId = r.number(),
      option = r.number(1),
      male = r.number(1);
    r.done();
    const response = packet(
      6,
      Buffer.concat([
        varint(requestId),
        Buffer.from([0, 0]),
        string(""),
        varint(0),
        varint(0),
        profile.id,
        varint(1),
        descriptor(profile, channel.profileSession.claims.exp * 1000),
      ]),
    );
    return {
      event: "profile-created",
      fields: { requestId, option, male, profileCount: 1 },
      response,
    };
  }
  return {
    event: "profile-operation-pending",
    fields: { opcode, bytes: body.length },
  };
}
module.exports = { handleProfile, profileToken, isProfileToken };
