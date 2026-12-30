"use strict";
// Matchmaking requests carry an authenticated participant grant for the client build.
const { Reader, packet, nativeUuid } = require("../wire.cjs");
const { localGameInfo, resolveGameServer, matchAssignment } = require("./group.cjs");
const { issueTicket, ticketPlayer, verifyTicket } = require("../tickets.cjs");
const { searchInput } = require("../input-matching.cjs");
const { findBuild } = require("../../../backend/src/build-policy.cjs");

const PRACTICE_PLAYLIST = Buffer.from("0200000000000000314c415649564552", "hex");
const NO_GROUP = Buffer.alloc(16);
const uuidFields = /^(.{8})(.{4})(.{4})(.{4})(.{12})$/u;
const uuidText = bytes => nativeUuid(bytes.toString("hex").replace(uuidFields, "$1-$2-$3-$4-$5"))
  .toString("hex").replace(uuidFields, "$1-$2-$3-$4-$5");

function lease(reader) {
  const token = reader.string(0x8000);
  const remaining = reader.number(Number.MAX_SAFE_INTEGER);
  const flags = reader.number(), flags2 = reader.number();
  return { token, remaining, flags, flags2 };
}

function parseMatchRequest(body, build) {
  const profile = findBuild(build);
  if (!profile) throw Error("Unsupported matchmaking build");
  // The Season 3 codec adds map/mode customization after the Season 2 fields.
  const customized = profile.codec === "season3";
  const r = new Reader(body);
  const authentication = lease(r), service = lease(r);
  const participants = [];
  const count = r.number(12);
  for (let i = 0; i < count; i++) {
    const identityType = r.number(255);
    const identity = r.bytes(r.number(63));
    const name = r.string(63), level = r.number(), rating = r.number();
    const pings = [];
    for (let j = r.number(64); j > 0; j--) pings.push([r.number(), r.number()]);
    const blocked = [];
    for (let j = r.number(256); j > 0; j--) blocked.push(r.number());
    const platform = r.number(), token = lease(r), permission = r.number(255);
    participants.push({ identityType, identity, name, level, rating, pings, blocked, platform, token, permission });
  }
  const playlists = [];
  for (let i = r.number(128); i > 0; i--)
    playlists.push({ id: r.bytes(16), name: r.string(63), variant: r.number(), flag: r.number(255) });
  const exclusions = [];
  for (let i = r.number(256); i > 0; i--) exclusions.push(r.bytes(16));
  const groupId = r.bytes(16), sessionId = r.bytes(16), developer = r.string(63);
  const target = r.bytes(16), timeout = r.number();
  // With the feature switch gameplayInputLocking: only the same input, a gamepad, a party without a common input.
  const input = [r.number(255), r.number(255), r.number(255)];
  const first = r.number(255), second = r.number(255);
  // On Season 3 (`customized`), the trailing 5 fields are `prevSessionInfo`:
  // myPlaylistId (16B), mySessionId (16B), myProxyId (varint), myPartySize (varint), myHasToxicPlayers (bool).
  const prevPlaylist = customized ? r.bytes(16) : null;
  const prevSession = customized ? r.bytes(16) : null;
  const prevProxyId = customized ? r.number() : null;
  const prevPartySize = customized ? r.number() : null;
  const tailFlag = r.number(255);
  const custom = customized ? 0 : tailFlag;
  const hasToxicPlayers = customized ? tailFlag : 0;
  r.done();
  return { authentication, service, participants, playlists, exclusions, groupId, sessionId,
    developer, target, timeout, input, first, second,
    map: prevPlaylist, mode: prevSession, mapVariant: prevProxyId, modeVariant: prevPartySize,
    prevPlaylist, prevSession, prevProxyId, prevPartySize, hasToxicPlayers, custom };
}

function handleMatch(opcode, body, channel, issuedTokens, { key, gameServer, matches, practiceSessionMs, matchmaking }) {
  if (opcode !== 0) {
    return { event: "match-operation-pending", fields: { opcode, bytes: body.length } };
  }
  const sessionLease = lease(new Reader(body));
  const authentication = issuedTokens.get(sessionLease.token);
  const authorized = authentication && authentication.expires > Date.now() && sessionLease.remaining > 0;
  if (!authorized) {
    return { event: "match-request-rejected", fields: {
      reason: "invalid-session", authenticationKnown: Boolean(authentication),
      authenticationActive: Boolean(authentication && authentication.expires > Date.now()),
    }, response: packet(1, Buffer.from([1])) };
  }
  const build = authentication.claims.appBuildId;
  const request = parseMatchRequest(body, build);
  const grouped = !request.groupId.equals(NO_GROUP);
  const practice = request.playlists.length === 1 && request.playlists[0].id.equals(PRACTICE_PLAYLIST);
  if (!request.participants.length || !request.playlists.length ||
      (practice && (grouped || request.participants.length !== 1))) {
    return { event: "match-request-rejected", fields: { reason: "unsupported-playlist-or-party" }, response: packet(1, Buffer.from([5])) };
  }
  const self = practice ? null : Buffer.from(authentication.claims.userId);
  // A party leader lists every member, normally without a group ID.
  const participant = practice ? request.participants[0]
    : request.participants.find(p => p.identityType === 2 && p.identity.equals(self));
  if (!participant?.token.remaining || !verifyTicket(key, participant.token.token, "mm", build, request.authentication.token))
    return { event: "match-request-rejected", fields: { reason: "invalid-matchmaking-token" }, response: packet(1, Buffer.from([1])) };
  if (!practice) {
    // The native map/mode fields are per-request values the client always sends (the mode slot
    // carries the requester's profile GUID, not a chosen game mode), so matchmaking is driven by
    // the playlist. Only an explicit custom flag or a playlist variant marks an unsupported match.
    if (request.custom || request.playlists.some(playlist => playlist.variant || playlist.flag))
      return { event: "match-request-rejected", fields: {
        reason: "unsupported-custom-match",
        custom: request.custom,
        playlists: request.playlists.map(p => ({ name: p.name, variant: p.variant, flag: p.flag })),
      }, response: packet(1, Buffer.from([5])) };
    // The typed participant ID repeats the platform identity advertised by auth;
    // the signed matchmaking grant binds the actual player to this login.
    if (!matchmaking || participant.identityType !== 2 ||
        !participant.identity.equals(self))
      return { event: "match-request-rejected", fields: { reason: "invalid-queue-identity" }, response: packet(1, Buffer.from([1])) };
    try {
      let response;
      const party = grouped ? matchmaking.readParty?.(uuidText(request.groupId), build)
        : matchmaking.playerParty?.(authentication.claims.profileId, build);
      if (grouped || request.participants.length > 1) {
        const seen = new Set();
        if (!party || !request.participants.every(p => {
          const id = p.identity.toString("ascii");
          if (p.identityType !== 2 || !p.identity.equals(Buffer.from(id)) || !party.members.includes(id) || seen.has(id)) return false;
          seen.add(id);
          return true;
        }) || (seen.size > 1 && seen.size !== party.members.length)) throw Error("Invalid party participants");
      }
      if (party?.members.length > 1)
        response = matchmaking.joinParty(party, channel, authentication, request.playlists, request.authentication.token, request.input);
      else response = matchmaking.join(channel, authentication, request.playlists, request.authentication.token, request.input);
      channel.matchSession = authentication;
      return { event: "match-queued", fields: { build, profile: authentication.claims.profileId,
        playlists: request.playlists.map(p => p.name),
        ...(matchmaking.inputMatchmaking ? { input: searchInput(request.input) } : {}) }, response };
    } catch (error) {
      return { event: "match-request-rejected", fields: { reason: error.message }, response: packet(1, Buffer.from([5])) };
    }
  }
  matchmaking?.leave(channel);
  channel.matchSession = authentication;
  const endpoint = resolveGameServer(gameServer, authentication);
  const ticket = issueTicket(key, "practice", build, request.authentication.token, ticketPlayer(authentication.claims));
  const gameInfo = localGameInfo(nativeUuid(authentication.claims.profileId), endpoint, "practice_zone");
  if (matches) {
    for (const [gameSession, entry] of matches)
      if (entry.expires <= Date.now()) matches.delete(gameSession);
    // Keyed by the game session, which outlives the hourly refresh of the login tokens; the
    // Practice world itself ends after its configured session length.
    matches.set(authentication.claims.gameSessionId, {
      ticket, gameInfo, endpoint, instance: "practice_zone", profile: authentication.claims.profileId,
      expires: Date.now() + practiceSessionMs,
    });
  }
  const assignment = matchAssignment(ticket, gameInfo);
  return { event: "practice-match-assigned", response: Buffer.concat([packet(1, Buffer.from([0])), assignment]), fields: {
    build: authentication.claims.appBuildId, participants: request.participants.length,
    playlist: request.playlists[0].name, instance: "practice_zone",
    pingCount: request.participants[0].pings.length,
  } };
}

module.exports = { parseMatchRequest, handleMatch, PRACTICE_PLAYLIST };
