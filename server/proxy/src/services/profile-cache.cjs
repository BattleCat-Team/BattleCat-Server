"use strict";
// profile_cache_front service: the client subscribes to the platform identity of each player it
// shows and keeps that player's profile record (name, identity) in its profile cache.
const crypto = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const { Reader, varint, string, packet, nativeUuid } = require("../wire.cjs");
const { DATA_DIRECTORY } = require("../../../backend/src/build-policy.cjs");

const BOTS = JSON.parse(fs.readFileSync(path.join(DATA_DIRECTORY, "content", "bots.json"), "utf8"));
const BOT_NAMES = [...BOTS.allies.names, ...BOTS.heroes.map((hero) => hero.name)];

/// Uplay, the typed identity kind of every player.
const UPLAY = 2;
const MAX_SUBSCRIPTIONS = 256;
/// Opcode 3 bodies below this size are not group data, which alone holds four UUIDs.
const MIN_GROUP_DATA = 64;
/// The record's flags: 1 adds the details blob with the displayed name, 2 the group data the player
/// publishes about itself, 8 the record's own name. The client uses that name as the player's
/// profile ID in party requests such as Make Leader; displayed names come from the details.
const DETAILS = 1;
const GROUP_DATA = 2;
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
function profileRecord({ userId, profileId, nameOnPlatform }, groupData) {
  // Displayed names stay below 64 bytes.
  let name = nameOnPlatform;
  while (Buffer.byteLength(name) > 63) name = name.slice(0, -1);
  const zero = Buffer.alloc(4);
  const details = Buffer.concat([
    nativeUuid(profileId), zero, zero, zero,
    blobString(name), blobString(name), blobString(name), blobString(""),
    zero, blobString(""), blobString(""),
  ]);
  return packet(2, Buffer.concat([
    varint(0), typedId(userId), string(profileId), varint(DETAILS | RECORD_NAME | (groupData ? GROUP_DATA : 0)),
    varint(details.length), details, groupData ?? Buffer.alloc(0),
  ]));
}

/// A game-server bot's profile carries its name index (see bots.json profilePrefix).
function botName(id) {
  if (!id.startsWith(BOTS.profilePrefix)) return undefined;
  const suffix = id.slice(BOTS.profilePrefix.length);
  if (!/^[0-9a-f]{12}$/u.test(suffix)) return undefined;
  return BOT_NAMES[parseInt(suffix.slice(0, 4), 16)];
}

/// Matches server/backend/src/social.js: Ubisoft Connect friends are keyed by a user ID distinct
/// from their profile ID so friend entries do not shadow match entries.
const connectUserIds = new Map();
function connectUserId(profile) {
  let cached = connectUserIds.get(profile);
  if (cached) return cached;
  const hex = crypto.createHash("sha256").update(`ubisoft-connect-user:${profile}`).digest("hex");
  cached = `${hex.slice(0, 8)}-${hex.slice(8, 12)}-4${hex.slice(13, 16)}-8${hex.slice(17, 20)}-${hex.slice(20, 32)}`;
  if (connectUserIds.size >= 16384) connectUserIds.delete(connectUserIds.keys().next().value);
  connectUserIds.set(profile, cached);
  return cached;
}

function sessionOf(issuedTokens, userId) {
  const now = Date.now();
  for (const session of issuedTokens.values())
    if (session &&
      (session.claims.userId === userId || connectUserId(session.claims.userId) === userId) &&
      session.expires > now) return session;
  return undefined;
}

// The client expires the in-game presence bit 22 seconds after the last record.
// Refresh from connected publishers, including players idling in the menu.
function refreshProfilePresence(channels, groupData) {
  const now = Date.now();
  const records = new Map();
  for (const { profileCacheSession: session, publishedGroupData } of channels) {
    if (session.expires <= now || !publishedGroupData) continue;
    const id = session.claims.userId;
    if (publishedGroupData === groupData.get(id)) {
      records.set(id, profileRecord(session.claims, publishedGroupData));
      const friendId = connectUserId(id);
      records.set(friendId, profileRecord({ ...session.claims, userId: friendId }, publishedGroupData));
    }
  }
  for (const channel of channels) {
    if (channel.profileCacheSession.expires <= now) continue;
    for (const id of channel.subscriptions) {
      const record = records.get(id);
      if (record) channel.push(record);
    }
  }
}

/// A peer drops its whole channel on a malformed record, so walk the native layout (2c9a910)
/// before relaying, and refuse another player's identity.
function checkGroupData(body, userId) {
  const r = new Reader(body);
  const identity = () => [r.number(255), r.bytes(r.number(61)).toString("ascii")];
  // Group hash, two token fingerprints, gear grade and flags.
  for (let i = 0; i < 5; i++) r.number(Number.MAX_SAFE_INTEGER);
  const activity = r.number(6);
  if (activity) r.bytes(16);
  if (activity === 1) { r.number(); r.number(); }
  r.bytes(32); // Patch and specialization.
  r.number(); // Group bits.
  r.number(); // Matchmaking data, then its uint64.
  for (let i = 0; r.bytes(1)[0] & 0x80; i++) if (i === 9) throw Error("Invalid group data");
  const [kind, id] = identity();
  // A client that has not resolved its first-party identity yet publishes an empty one.
  if (id && (kind !== UPLAY || id !== userId)) throw Error("Group data names another player");
  for (let count = r.number(64); count; count--) identity();
  r.bytes(32); // Playlist and player card.
  r.bytes(16 * r.number(64)); // Badges.
  r.number(); // Prestige level.
  r.done();
}

/// Opcode 0 authenticates the channel; opcode 1 subscribes to (or drops) a typed identity.
/// Opcode 3 publishes the player's group data, which peers need before they treat the player as arrived. Profile token updates (4) need no answer.
function handleProfileCache(opcode, body, channel, issuedTokens, { channels = new Set(), groupData = new Map() } = {}) {
  const r = new Reader(body);
  if (opcode === 0) {
    const token = r.string(1023), remaining = r.number(Number.MAX_SAFE_INTEGER);
    const flags = r.number(), flags2 = r.number();
    r.done();
    const session = issuedTokens.get(token);
    if (!session || session.expires <= Date.now() || !remaining) throw Error("Invalid profile cache session");
    channel.profileCacheSession = session;
    channel.publishedGroupData = undefined;
    channel.subscriptions = new Set();
    channels.add(channel);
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
    if (session) {
      const data = groupData.get(session.claims.userId);
      const publishing = data && [...channels].some(source => source.publishedGroupData === data &&
        source.profileCacheSession.expires > Date.now());
      return { event: "profile-cache-profile-sent", fields: {},
        response: profileRecord({ ...session.claims, userId: id }, publishing ? data : undefined) };
    }
    const bot = botName(id);
    if (bot) return { event: "profile-cache-bot-sent", fields: {}, response: profileRecord({ userId: id, profileId: id, nameOnPlatform: bot }) };
    return { event: "profile-cache-profile-unknown", fields: {} };
  }
  if (opcode === 3 && body.length >= MIN_GROUP_DATA) {
    const { claims } = channel.profileCacheSession;
    checkGroupData(body, claims.userId);
    const previous = groupData.get(claims.userId);
    if (previous?.equals(body)) {
      channel.publishedGroupData = previous;
      return undefined;
    }
    const data = Buffer.from(body);
    channel.publishedGroupData = data;
    groupData.set(claims.userId, data);
    const record = profileRecord(claims, data);
    const friendId = connectUserId(claims.userId);
    const friendRecord = profileRecord({ ...claims, userId: friendId }, data);
    let subscribers = 0;
    for (const other of channels) {
      if (other.subscriptions.has(claims.userId)) { other.push(record); subscribers++; }
      if (other.subscriptions.has(friendId)) { other.push(friendRecord); subscribers++; }
    }
    return { event: "profile-cache-group-data", fields: { bytes: data.length, subscribers } };
  }
  return { event: "profile-cache-operation-ignored", fields: { opcode, bytes: body.length } };
}

module.exports = { connectUserId, handleProfileCache, profileRecord, refreshProfilePresence };
