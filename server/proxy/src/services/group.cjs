"use strict";
// Group play tokens assign the menu or a match instance.
const { Reader, varint, zigzag, string, lease, packet } = require("../wire.cjs");
const { BUILDS } = require("../../../backend/src/build-policy.cjs");
const { issueTicket, ticketPlayer } = require("../tickets.cjs");

const ZERO_GUID = Buffer.alloc(16);

/// Connection type 1 = Keel, 2 = legacy, 0 = no client.
const DEFAULT_GAME_SERVER = { address: "127.0.0.1", port: BUILDS[0].defaultPort, connectionType: 1 };
/// Group and server_list must name the same instance or the client queues another join.
const LOCAL_INSTANCE_NAME = "pvp_zone";
/// Every join opens three group channels and proceeds once two of them hold the play token.
const JOIN_TOKEN_CHANNELS = 2;

function rawString(value) {
  const bytes = Buffer.from(value, "utf8");
  const length = Buffer.alloc(4);
  length.writeUInt32LE(bytes.length);
  return Buffer.concat([length, bytes]);
}

/// Grants handed out with assignments carry a one-hour lifetime.
function localGrant(value) {
  return lease(value, 3600);
}

function localMatchSettings() {
  // MatchSettings fields in native parser order, including empty values; the typed ID is
  // followed by a separate uint8 before the doubles.
  return Buffer.concat([
    Buffer.from([0, 0]),
    varint(0),
    Buffer.alloc(8),
    Buffer.alloc(8),
    varint(0),
    varint(0),
    Buffer.alloc(4),
    Buffer.from([0, 0]),
    varint(0),
    varint(0),
    varint(0),
    varint(0),
    varint(0),
  ]);
}

/// GameInfo endpoint: address bytes (< 64), uint16 port, zigzag int32 connection type.
function gameServerEndpoint({ address, port, connectionType } = DEFAULT_GAME_SERVER) {
  const bytes = Buffer.from(address, "utf8");
  if (bytes.length >= 64 || bytes.includes(0)) throw Error("Invalid game-server address");
  if (!Number.isInteger(port) || port < 0 || port > 0xffff) throw Error("Invalid game-server port");
  return Buffer.concat([varint(bytes.length), bytes, varint(port), zigzag(connectionType)]);
}

/// "<appBuildId>=<address>:<port>,..." -> Map(appBuildId -> endpoint).
function parseGameServerEndpoints(text, connectionType = DEFAULT_GAME_SERVER.connectionType) {
  const endpoints = new Map();
  for (const entry of String(text || "").split(",").map((part) => part.trim()).filter(Boolean)) {
    const match = /^([A-Za-z0-9_.-]{1,64})=([^:=\s]+):(\d{1,5})$/u.exec(entry);
    if (!match) throw Error(`Invalid game-server endpoint entry: ${entry}`);
    const endpoint = { address: match[2], port: Number(match[3]), connectionType };
    gameServerEndpoint(endpoint);
    endpoints.set(match[1], endpoint);
  }
  return endpoints;
}

/// Each client build has its own game-server listener; route by the session's appBuildId.
function gameServerForSession(endpoints, fallback = DEFAULT_GAME_SERVER) {
  return (session) => {
    const build = session?.claims?.appBuildId;
    if (build === undefined) return fallback;
    const endpoint = endpoints.get(build);
    if (!endpoint) throw Error(`No game server for client build ${build}`);
    return endpoint;
  };
}

function resolveGameServer(gameServer, session) {
  return typeof gameServer === "function" ? gameServer(session) : gameServer;
}

/// Location blob: uint32 proxy ID, then raw instance name and type strings.
function locationInstance(name = LOCAL_INSTANCE_NAME) {
  const blob = Buffer.concat([Buffer.alloc(4), rawString(name), rawString("pvp_zone")]);
  return Buffer.concat([varint(blob.length), blob]);
}

/// GameInfo begins with the location blob; field order follows the native parser.
function localGameInfo(sessionGuid, gameServer = DEFAULT_GAME_SERVER, instance = LOCAL_INSTANCE_NAME) {
  return Buffer.concat([
    locationInstance(instance),
    gameServerEndpoint(gameServer),
    sessionGuid, // Native GameInfo +280: shared PvP session, also used for chat channel names.
    ZERO_GUID,
    varint(0),
    varint(0),
    string(""),
    localMatchSettings(),
    Buffer.from([0, 0, 0, 0, 0, 0]),
    varint(0),
    varint(0),
    varint(0),
  ]);
}

/// Native pvp_match opcode 3 hands a gameplay destination to the searching client.
function matchAssignment(ticket, gameInfo) {
  return packet(3, Buffer.concat([localGrant(ticket), localGrant(ticket), Buffer.alloc(4), gameInfo]));
}

/// Opcode 44: party GUID, two grants and GameInfo. The party ID must match the request.
function serverPlayTokenResponse(request, partyGuid = ZERO_GUID, gameServer = DEFAULT_GAME_SERVER, match = undefined, menuTicket = undefined) {
  if (!Buffer.isBuffer(request) || request.length !== 32) throw Error("Invalid server-token request");
  if (!Buffer.isBuffer(partyGuid) || partyGuid.length !== 16) throw Error("Invalid local party GUID");
  const profileGuid = request.subarray(16, 32);
  // The default (menu) instance has no match, but the game server still verifies a real ticket;
  // only tests and legacy callers fall back to the placeholder strings.
  return packet(44, Buffer.concat([
    partyGuid,
    localGrant(match?.ticket ?? menuTicket ?? "revival-local-server-ticket"),
    localGrant(match?.ticket ?? menuTicket ?? "revival-local-match-ticket"),
    match?.gameInfo ?? localGameInfo(profileGuid, gameServer),
  ]));
}

function loadedMatchResponse(channel, match) {
  if (!match.loaded || match.sessionRestored) return;
  const request = channel.playTokenRequest;
  const response = serverPlayTokenResponse(request, request.subarray(0, 16), match.endpoint, match);
  match.sessionRestored = true;
  delete channel.pendingMatch;
  return response;
}

/// Opcode 0 authenticates the channel; opcode 42 (party GUID, profile GUID) requests the
/// server play token. Matchmaking assignments (`matches`, keyed by the game session) take
/// precedence over the default instance.
function handleGroup(opcode, body, channel, issuedTokens, {
  matchKey,
  gameServer = DEFAULT_GAME_SERVER,
  assignments = new Map(),
  matches = new Map(),
} = {}) {
  if (opcode === 0) {
    const r = new Reader(body);
    const token = r.string(1023), remaining = r.number(Number.MAX_SAFE_INTEGER);
    const flags = r.number(), flags2 = r.number(), option = r.number(1);
    r.done();
    const session = issuedTokens.get(token);
    if (!session || session.expires <= Date.now() || !remaining) throw Error("Invalid group session");
    channel.groupSession = session;
    channel.groupToken = token;
    return { event: "group-hello-replied", fields: { remaining, flags, flags2, option }, response: packet(1, varint(0)) };
  }
  if (!channel.groupSession || channel.groupSession.expires <= Date.now()) throw Error("Group channel is unauthenticated");
  if (opcode !== 42) return { event: "group-operation-pending", fields: { opcode, bytes: body.length } };
  if (!Buffer.isBuffer(body) || body.length !== 32) throw Error("Invalid server-token request");
  channel.playTokenRequest = body;
  const match = matches.get(channel.groupSession.claims.gameSessionId);
  if (match && match.expires <= Date.now()) return { event: "group-match-assignment-expired", fields: {} };
  gameServer = match?.endpoint ?? resolveGameServer(gameServer, channel.groupSession);
  const fields = {
    partyGuid: body.subarray(0, 16).toString("hex"),
    profileGuid: body.subarray(16, 32).toString("hex"),
    gameServer: `${gameServer.address}:${gameServer.port}/type${gameServer.connectionType}`,
    instance: match?.instance ?? LOCAL_INSTANCE_NAME,
  };
  // The third channel waits until the current match has loaded before restoring its session ID.
  const key = `${channel.groupToken}:${fields.partyGuid}:${fields.profileGuid}:${fields.gameServer}`;
  let assignment = assignments.get(key);
  if (!assignment || assignment.ticket !== match?.ticket)
    assignments.set(key, (assignment = { delivered: new Set(), ticket: match?.ticket }));
  if (assignment.delivered.has(channel.channel) || assignment.delivered.size >= JOIN_TOKEN_CHANNELS) {
    if (!assignment.delivered.has(channel.channel) && match?.match && !match.sessionRestored) {
      channel.pendingMatch = match;
      const response = loadedMatchResponse(channel, match);
      if (response) return { event: "group-loaded-match-restored", fields, response };
    }
    return { event: "group-server-play-token-already-assigned", fields: { ...fields, assignedThroughChannel: Math.max(...assignment.delivered) } };
  }
  assignment.delivered.add(channel.channel);
  // Without a match, the client still joins the menu world, which needs a real "menu" ticket bound
  // to this login (the game server rejects the placeholder). The key is absent only in unit tests.
  const menuTicket = match?.ticket || !matchKey ? undefined
    : issueTicket(matchKey, "menu", channel.groupSession.claims.appBuildId, channel.groupToken, ticketPlayer(channel.groupSession.claims));
  const response = serverPlayTokenResponse(body, body.subarray(0, 16), gameServer, match, menuTicket);
  return { event: "group-server-play-token-replied", fields: { ...fields, bytes: response.length }, response };
}

/// Play-token requests wait `delayMs`; other group operations run immediately.
function scheduleGroupRequest(opcode, body, channel, issuedTokens, getOptions,
  { delayMs = 0, isActive = () => true, onResult, onError, schedule = setTimeout }) {
  const processRequest = () => {
    if (!isActive()) return;
    try {
      onResult(handleGroup(opcode, body, channel, issuedTokens, getOptions()));
    } catch (error) {
      onError(error);
    }
  };
  if (opcode === 42 && delayMs) schedule(processRequest, delayMs);
  else processRequest();
}

/// Clears the Practice assignment and sends a menu token through the newest group channel.
function prepareMenuReturn(profile, { matchKey, matches, groupChannels, gameServer = DEFAULT_GAME_SERVER }) {
  const games = [...matches].filter(([, match]) => match.profile === profile).map(([game]) => game);
  if (!games.length) throw Error("No Practice assignment for this player");
  const channel = [...groupChannels]
    .filter((opened) => opened.playTokenRequest && opened.groupSession.expires > Date.now() &&
      games.includes(opened.groupSession.claims.gameSessionId)).at(-1);
  if (!channel) throw Error("The player has no group channel to receive the menu");
  const request = channel.playTokenRequest;
  // The menu world verifies a real "menu" ticket; without one the client keeps its match grant and
  // rejoins the released match world, which never finishes loading. (matchKey is absent only in tests.)
  const menuTicket = matchKey
    ? issueTicket(matchKey, "menu", channel.groupSession.claims.appBuildId, channel.groupToken, ticketPlayer(channel.groupSession.claims))
    : undefined;
  const response = serverPlayTokenResponse(request, request.subarray(0, 16), resolveGameServer(gameServer, channel.groupSession), undefined, menuTicket);
  return { games, channel, response };
}

function returnToMenu(profile, options) {
  const { games, channel, response } = prepareMenuReturn(profile, options);
  for (const game of games) options.matches.delete(game);
  channel.push(response);
  return { games: games.length, channel: channel.channel };
}

module.exports = {
  handleGroup,
  returnToMenu,
  prepareMenuReturn,
  scheduleGroupRequest,
  serverPlayTokenResponse,
  loadedMatchResponse,
  gameServerEndpoint,
  parseGameServerEndpoints,
  gameServerForSession,
  resolveGameServer,
  locationInstance,
  localGameInfo,
  matchAssignment,
  localGrant,
  DEFAULT_GAME_SERVER,
  LOCAL_INSTANCE_NAME,
};
