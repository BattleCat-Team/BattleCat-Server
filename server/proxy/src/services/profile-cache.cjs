"use strict";
// profile_cache_front service: the client subscribes to the platform identity of each player it
// shows and keeps that player's profile record (name, identity) in its profile cache.
const fs = require("node:fs");
const path = require("node:path");
const { Reader, varint, string, packet, nativeUuid } = require("../wire.cjs");
const { DATA_DIRECTORY } = require("../../../backend/src/build-policy.cjs");

const BOTS = JSON.parse(fs.readFileSync(path.join(DATA_DIRECTORY, "content", "bots.json"), "utf8"));
const BOT_NAMES = [...BOTS.allies.names, ...BOTS.heroes.map((hero) => hero.name)];

/// Uplay, the typed identity kind of every player.
const UPLAY = 2;
const MAX_SUBSCRIPTIONS = 256;
/// The record's flags: 1 adds the details blob with the displayed name, 8 the record's own name.
const DETAILS = 1;
const RECORD_NAME = 8;

function typedId(id) {
  return Buffer.concat([varint(UPLAY), string(id)]);
}

/// Strings inside the details blob carry a uint32 length.
function blobString(value) {
  const bytes = Buffer.from(value, "utf8");
  const length = Buffer.alloc(4);
  length.writeUInt32LE(bytes.length);
  return Buffer.concat([length, bytes]);
}

/// Message 2: the record's age in seconds, then the record. The client (2c9a710, 2c9ae00) keeps
/// the displayed name at details +32 and an alternative at +208; the second string (+120, user
/// record +304) is the gamer tag other players' kill feed and death screen show (1ca3710). The
/// other strings stay empty.
function profileRecord({ userId, profileId, nameOnPlatform }) {
  // The record's own name holds fewer than 64 bytes.
  let name = nameOnPlatform;
  while (Buffer.byteLength(name) > 63) name = name.slice(0, -1);
  const zero = Buffer.alloc(4);
  const details = Buffer.concat([
    nativeUuid(profileId), zero, zero, zero,
    blobString(name), blobString(name), blobString(name), blobString(""),
    zero, blobString(""), blobString(""),
  ]);
  return packet(2, Buffer.concat([
    varint(0), typedId(userId), string(name), varint(DETAILS | RECORD_NAME), varint(details.length), details,
  ]));
}

/// A game-server bot's profile carries its name index (see bots.json profilePrefix).
function botName(id) {
  if (!id.startsWith(BOTS.profilePrefix)) return undefined;
  const suffix = id.slice(BOTS.profilePrefix.length);
  if (!/^[0-9a-f]{12}$/u.test(suffix)) return undefined;
  return BOT_NAMES[parseInt(suffix.slice(0, 4), 16)];
}

function sessionOf(issuedTokens, userId) {
  const now = Date.now();
  for (const session of issuedTokens.values())
    if (session && session.expires > now && session.claims.userId === userId) return session;
  return undefined;
}

/// Opcode 0 authenticates the channel; opcode 1 subscribes to (or drops) a typed identity.
/// Local data (3) and profile token updates (4) need no answer.
function handleProfileCache(opcode, body, channel, issuedTokens) {
  const r = new Reader(body);
  if (opcode === 0) {
    const token = r.string(1023), remaining = r.number(Number.MAX_SAFE_INTEGER);
    const flags = r.number(), flags2 = r.number();
    r.done();
    const session = issuedTokens.get(token);
    if (!session || session.expires <= Date.now() || !remaining) throw Error("Invalid profile cache session");
    channel.profileCacheSession = session;
    channel.subscriptions = new Set();
    return { event: "profile-cache-hello-accepted", fields: { remaining, flags, flags2 } };
  }
  if (!channel.profileCacheSession || channel.profileCacheSession.expires <= Date.now())
    throw Error("Profile cache channel is unauthenticated");
  if (opcode === 1) {
    const kind = r.number(255), id = r.bytes(r.number(61)).toString("ascii"), subscribed = r.number(1);
    r.done();
    if (kind !== UPLAY) return { event: "profile-cache-subscription-ignored", fields: { kind, id, subscribed } };
    if (!subscribed) {
      channel.subscriptions.delete(id);
      return { event: "profile-cache-unsubscribed", fields: {} };
    }
    if (!channel.subscriptions.has(id) && channel.subscriptions.size >= MAX_SUBSCRIPTIONS) throw Error("Profile cache subscription limit");
    channel.subscriptions.add(id);
    const session = sessionOf(issuedTokens, id);
    if (session) return { event: "profile-cache-profile-sent", fields: {}, response: profileRecord(session.claims) };
    const bot = botName(id);
    if (bot) return { event: "profile-cache-bot-sent", fields: {}, response: profileRecord({ userId: id, profileId: id, nameOnPlatform: bot }) };
    return { event: "profile-cache-profile-unknown", fields: {} };
  }
  return { event: "profile-cache-operation-ignored", fields: { opcode, bytes: body.length } };
}

module.exports = { handleProfileCache, profileRecord };
