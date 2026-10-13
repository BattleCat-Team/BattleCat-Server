"use strict";
const { randomBytes } = require("node:crypto");
const { Reader, varint, string, packet } = require("./local-proxy-auth.cjs");
const profiles = new Map();
const PROFILE_TOKEN_LIFETIME_SECONDS = 3600;
function profileId(uuid) {
  const b = Buffer.from(uuid.replaceAll("-", ""), "hex");
  return Buffer.from([
    b[3],
    b[2],
    b[1],
    b[0],
    b[5],
    b[4],
    b[7],
    b[6],
    ...b.subarray(8),
  ]);
}
// Empty or expired profile grants block both game-server join paths.
function profileToken(profile, now = Date.now()) {
  if (!profile.token || profile.tokenExpires - now < 60000) {
    profile.token = randomBytes(32).toString("base64url");
    profile.tokenExpires = now + PROFILE_TOKEN_LIFETIME_SECONDS * 1000;
  }
  return {
    token: profile.token,
    remaining: Math.floor((profile.tokenExpires - now) / 1000),
  };
}
function isProfileToken(token, now = Date.now()) {
  for (const profile of profiles.values())
    if (profile.token === token && profile.tokenExpires > now) return true;
  return false;
}
// Descriptor order: GPID, uint, bool, uint64 x2, strings x2, bools x2, optional grant.
function descriptor(profile) {
  const { token, remaining } = profileToken(profile);
  return Buffer.concat([
    profile.id,
    varint(0),
    Buffer.from([profile.male]),
    varint(0),
    varint(0),
    string(""),
    string(""),
    Buffer.from([0, 0, 1]),
    string(token),
    varint(remaining),
    varint(0),
    varint(0),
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
    channel.profileSession = session;
    // Startup List and later Create must return the same local profile.
    const user = session.claims.userId;
    if (!profiles.has(user)) {
      if (profiles.size >= 64) throw Error("Local profile count limit");
      profiles.set(user, { id: profileId(session.claims.profileId), male: 1 });
    }
    return {
      event: "profile-hello-accepted",
      fields: { remaining, flags, flags2, extra },
    };
  }
  if (!channel.profileSession || channel.profileSession.expires <= Date.now())
    throw Error("Profile channel is unauthenticated");
  if (opcode === 1) {
    const requestId = r.number(),
      count = r.number(64),
      requested = [];
    for (let i = 0; i < count; i++) requested.push(r.bytes(16));
    r.done();
    // Both state flags and the short string are mandatory even for an empty profile.
    const profile = profiles.get(channel.profileSession.claims.userId);
    const entries =
      profile && (!count || requested.some((id) => id.equals(profile.id)))
        ? [descriptor(profile)]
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
    const user = channel.profileSession.claims.userId;
    if (!profiles.has(user)) {
      if (profiles.size >= 64) throw Error("Local profile count limit");
      profiles.set(user, {
        id: profileId(channel.profileSession.claims.profileId),
        male,
      });
    }
    const profile = profiles.get(user);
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
        descriptor(profile),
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
