"use strict";
// Group play tokens assign the menu or a match instance.
const { Reader, varint, zigzag, string, lease, packet, nativeUuid } = require("../wire.cjs");
const { BUILDS } = require("../../../backend/src/build-policy.cjs");
const { issueTicket, ticketPlayer } = require("../tickets.cjs");

const ZERO_GUID = Buffer.alloc(16);

/// Connection type 1 = Keel, 2 = legacy, 0 = no client.
const DEFAULT_GAME_SERVER = { address: "127.0.0.1", port: BUILDS[0].defaultPort, connectionType: 1 };
/// Group and server_list must name the same instance or the client queues another join.
const LOCAL_INSTANCE_NAME = "pvp_zone";
/// Every join opens three group channels and proceeds once two of them hold the play token.
const JOIN_TOKEN_CHANNELS = 2;
const MENU_RETURN_WINDOW_MS = 90_000;
/// How often a held token request looks whether its match is over.
const HELD_REQUEST_CHECK_MS = 1000;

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

function sharedPartyGuid(session, playerParty) {
  const { profileId, appBuildId } = session.claims;
  const party = playerParty?.(profileId, appBuildId);
  return party?.members.length > 1 ? nativeUuid(party.id) : undefined;
}

/// Location blob: uint32 proxy ID, then raw instance name and type strings. The HUD shows the proxy ID's region.
function locationInstance(name = LOCAL_INSTANCE_NAME, gameServer = DEFAULT_GAME_SERVER) {
  const proxyId = Buffer.alloc(4);
  proxyId.writeUInt32LE(gameServer.proxyId ?? 0);
  const blob = Buffer.concat([proxyId, rawString(name), rawString("pvp_zone")]);
  return Buffer.concat([varint(blob.length), blob]);
}

/// GameInfo begins with the location blob; field order follows the native parser.
function localGameInfo(sessionGuid, gameServer = DEFAULT_GAME_SERVER, instance = LOCAL_INSTANCE_NAME) {
  return Buffer.concat([
    locationInstance(instance, gameServer),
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
function matchAssignment(ticket, gameInfo, groupGrant) {
  return packet(3, Buffer.concat([
    localGrant(ticket),
    localGrant(ticket),
    lease(groupGrant ?? "", groupGrant ? 120 : 0),
    gameInfo,
  ]));
}

/// Opcode 44: destination party GUID, two grants and GameInfo.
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
  const response = serverPlayTokenResponse(request, match.partyGuid ?? request.subarray(0, 16), match.endpoint, match);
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
  playerParty,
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
  if (opcode === 43) {
    const r = new Reader(body);
    const party = r.bytes(16);
    const hasParty = r.number(1);
    const grant = r.string(1023);
    const remaining = r.number(Number.MAX_SAFE_INTEGER);
    r.number();
    r.number();
    r.done();
    const now = Date.now();
    const { gameSessionId, profileId } = channel.groupSession.claims;
    const match = matches.get(gameSessionId);
    const handoff = match?.partyHandoff;
    if (!hasParty || !remaining || !handoff || handoff.expires <= now || match.expires <= now ||
        !party.equals(handoff.party) || grant !== handoff.grant ||
        issuedTokens.get(handoff.login) !== channel.groupSession)
      return { event: "group-party-handoff-rejected", fields: {} };
    const request = Buffer.concat([party, nativeUuid(profileId)]);
    channel.partyGuid = Buffer.from(party);
    const response = serverPlayTokenResponse(request, party, match.endpoint, match);
    const followers = handoff.followers;
    handoff.followers = [];
    for (const send of followers) send();
    return { event: "group-party-handoff-replied", fields: { followers: followers.length, bytes: response.length }, response };
  }
  // A party leader registers members (51) and their group (2); replies 52 and 3 carry the
  // party GUID and a group grant, and 3 also an empty (int, GUID) pair and byte list.
  if (opcode === 51 || opcode === 2) {
    if (body.length < 16) throw Error("Invalid group request");
    const session = channel.groupSession;
    const grant = localGrant(matches.get(session.claims.gameSessionId)?.ticket ?? (matchKey
      ? issueTicket(matchKey, "menu", session.claims.appBuildId, channel.groupToken, ticketPlayer(session.claims))
      : "revival-local-group-token"));
    const party = body.subarray(0, 16);
    if (!party.equals(ZERO_GUID)) channel.partyGuid = Buffer.from(party);
    const response = opcode === 51 ? packet(52, Buffer.concat([party, grant]))
      : packet(3, Buffer.concat([party, grant, varint(0), ZERO_GUID, varint(0)]));
    return { event: "group-party-replied", fields: { opcode, bytes: response.length }, response };
  }
  if (opcode !== 42) return { event: "group-operation-pending", fields: { opcode, bytes: body.length } };
  if (!Buffer.isBuffer(body) || body.length !== 32) throw Error("Invalid server-token request");
  channel.playTokenRequest = body;
  if (!body.subarray(0, 16).equals(ZERO_GUID)) channel.partyGuid = Buffer.from(body.subarray(0, 16));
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
  // `assignments` belongs to one connection. The game asks again on a new one when only its connection to this proxy
  // broke. A token would make it join the match it is playing once more, which ends in a black screen.
  if (match?.loaded && ![...assignments.values()].some(({ ticket }) => ticket === match.ticket))
    return { event: "group-play-token-held", fields, held: match };
  // Menu worlds have no ticket to tell them apart: every return to the menu is a join of its own.
  let assignment = assignments.get(key);
  const menuReturns = channel.groupSession.menuReturns ?? 0;
  if (!assignment || assignment.ticket !== match?.ticket || assignment.menuReturns !== menuReturns)
    assignments.set(key, (assignment = { delivered: new Set(), ticket: match?.ticket, menuReturns }));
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
  // A fresh login has no native party yet. A return from a world retains the party
  // across the new group channels on that same authenticated login.
  const returning = channel.groupSession.menuReturnUntil > Date.now();
  const party = (match ? match.partyGuid : returning ? sharedPartyGuid(channel.groupSession, playerParty) : undefined)
    ?? body.subarray(0, 16);
  const response = serverPlayTokenResponse(body, party, gameServer, match, menuTicket);
  if (!match) {
    // The extension VPS that runs this player's menu; undefined on this machine.
    channel.groupSession.menuWorker = gameServer.worker;
    channel.groupSession.menuTokenSeq = (channel.groupSession.menuTokenSeq ?? 0) + 1;
  }
  return { event: "group-server-play-token-replied", fields: { ...fields, bytes: response.length }, response };
}

/// Play-token requests wait `delayMs`; other group operations run immediately.
function scheduleGroupRequest(opcode, body, channel, issuedTokens, getOptions,
  { delayMs = 0, isActive = () => true, onResult, onError, schedule = setTimeout, askAgain }) {
  const processRequest = () => {
    if (!isActive()) return;
    try {
      const result = handleGroup(opcode, body, channel, issuedTokens, getOptions());
      onResult(result);
      if (result?.held) answerAfterMatch(result.held, channel.groupSession.menuReturnUntil);
    } catch (error) {
      onError(error);
    }
  };
  // Only a player who lost their match still needs the answer: others were sent to the menu or their next match.
  const answerAfterMatch = (match, menuReturnUntil) => schedule(() => {
    if (!isActive()) return;
    const { claims, menuReturnUntil: returnUntil } = channel.groupSession;
    const current = getOptions().matches.get(claims.gameSessionId);
    if (current === match) answerAfterMatch(match, menuReturnUntil);
    else if (!current && returnUntil === menuReturnUntil) (askAgain ?? processRequest)();
  }, HELD_REQUEST_CHECK_MS);
  if (opcode === 42 && delayMs) schedule(processRequest, delayMs);
  else processRequest();
}

/// Sends a player who is not searching into a match through their newest group channel.
function playerHandoff(groupChannels, profile, build) {
  const find = (session) => [...groupChannels].findLast((c) => c.playTokenRequest && c.groupSession.expires > Date.now() &&
    c.groupSession.claims.profileId === profile && c.groupSession.claims.appBuildId === build &&
    (!session || c.groupSession.claims.gameSessionId === session));
  const found = find();
  if (!found) return;
  const { gameSessionId } = found.groupSession.claims;
  return {
    authentication: found.groupSession,
    authenticationToken: found.groupToken,
    connected: () => Boolean(find(gameSessionId)),
    /// Returns the send step so a whole roster can be checked before anyone moves.
    prepare(match, partyId) {
      const channel = find(gameSessionId);
      if (!channel) throw Error("A player has no group channel to receive the match");
      const request = channel.playTokenRequest;
      // A party member drops a pushed token that does not name its current party.
      const party = partyId ? nativeUuid(partyId) : request.subarray(0, 16);
      const response = serverPlayTokenResponse(request, party, match.endpoint, match);
      return () => find(gameSessionId)?.push(response);
    },
  };
}

/// Clears the Practice assignment and sends a menu token through the newest group channel.
function prepareMenuReturn(profile, { matchKey, matches, groupChannels, gameServer = DEFAULT_GAME_SERVER, playerParty }) {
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
  const party = sharedPartyGuid(channel.groupSession, playerParty) ?? channel.partyGuid ?? request.subarray(0, 16);
  const menuServer = resolveGameServer(gameServer, channel.groupSession);
  channel.groupSession.menuWorker = menuServer.worker;
  const response = serverPlayTokenResponse(request, party, menuServer, undefined, menuTicket);
  return { games, channel, response };
}

function returnToMenu(profile, options) {
  const { games, channel, response } = prepareMenuReturn(profile, options);
  for (const game of games) options.matches.delete(game);
  // A game that has already left its world may still be loading the frontend, as after `groupTokenDelayMs`.
  if (options.delayMs) {
    const tokenSeq = channel.groupSession.menuTokenSeq ?? 0;
    channel.groupSession.menuReturnUntil = Date.now() + options.delayMs + MENU_RETURN_WINDOW_MS;
    setTimeout(() => {
      if ((channel.groupSession.menuTokenSeq ?? 0) !== tokenSeq) return;
      pushMenuReturn(channel, response);
    }, options.delayMs);
  } else {
    pushMenuReturn(channel, response);
  }
  return { games: games.length, channel: channel.channel };
}

function pushMenuReturn(channel, response) {
  channel.groupSession.menuReturnUntil = Date.now() + MENU_RETURN_WINDOW_MS;
  channel.groupSession.menuTokenSeq = (channel.groupSession.menuTokenSeq ?? 0) + 1;
  channel.groupSession.menuReturns = (channel.groupSession.menuReturns ?? 0) + 1;
  channel.push(response);
}

/// Re-issues a menu play token for a player whose menu world load stalled at 0% (superseded
/// level_frontend streaming) and left via changeServer to reload level_frontend cleanly.
function recoverMenu(profile, { matchKey, matches, groupChannels, gameServer = DEFAULT_GAME_SERVER, playerParty, delayMs = 0 }) {
  const now = Date.now();
  if ([...matches.values()].some((match) => match.profile === profile && match.expires > now))
    throw Error("The player has an active match assignment");
  const channel = [...groupChannels]
    .filter((opened) => opened.playTokenRequest && opened.groupSession.expires > now &&
      opened.groupSession.claims.profileId === profile).at(-1);
  if (!channel) throw Error("The player has no group channel to receive the menu");
  const request = channel.playTokenRequest;
  const menuTicket = matchKey
    ? issueTicket(matchKey, "menu", channel.groupSession.claims.appBuildId, channel.groupToken, ticketPlayer(channel.groupSession.claims))
    : undefined;
  const party = sharedPartyGuid(channel.groupSession, playerParty) ?? channel.partyGuid ?? request.subarray(0, 16);
  const menuServer = resolveGameServer(gameServer, channel.groupSession);
  channel.groupSession.menuWorker = menuServer.worker;
  const response = serverPlayTokenResponse(request, party, menuServer, undefined, menuTicket);
  if (delayMs) {
    const tokenSeq = channel.groupSession.menuTokenSeq ?? 0;
    channel.groupSession.menuReturnUntil = now + delayMs + MENU_RETURN_WINDOW_MS;
    setTimeout(() => {
      if ((channel.groupSession.menuTokenSeq ?? 0) !== tokenSeq) return;
      pushMenuReturn(channel, response);
    }, delayMs);
  } else {
    pushMenuReturn(channel, response);
  }
  return { channel: channel.channel };
}

module.exports = {
  handleGroup,
  returnToMenu,
  prepareMenuReturn,
  pushMenuReturn,
  recoverMenu,
  playerHandoff,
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
