"use strict";
// server_list service: joins the instance assigned by group (or matchmaking) and hands
// out the game-server endpoint with the grant the client presents to the game server.
const { Reader, varint, string, packet } = require("../wire.cjs");
const { isProfileToken } = require("./profile.cjs");
const { issueTicket, ticketPlayer } = require("../tickets.cjs");
const {
  gameServerEndpoint,
  resolveGameServer,
  locationInstance,
  localGrant,
  DEFAULT_GAME_SERVER,
  LOCAL_INSTANCE_NAME,
} = require("./group.cjs");

// Match the client_auth override to the native default limit of 50.
const BAD_SERVER_PING_DIFF_LIMIT = 50;
// Meaning unknown; the join job resets this ID to zero, so use a nonzero local ID.
const LOCAL_SERVER_ID = 1;

/// The menu join ticket names the verified player for the game server.
function menuTicket(key, channel) {
  const { claims } = channel.serverListSession;
  return issueTicket(key, "menu", claims.appBuildId, channel.serverListToken, ticketPlayer(claims));
}

// Request/response pairs: 0/1, 3/4, 5/6, 7/8.
function handleServerList(
  opcode,
  body,
  channel,
  issuedTokens,
  { key, gameServer = DEFAULT_GAME_SERVER, matches = new Map() } = {},
) {
  const r = new Reader(body);
  if (opcode === 0) {
    const token = r.string(1023),
      remaining = r.number(Number.MAX_SAFE_INTEGER);
    const flags = r.number(),
      flags2 = r.number();
    r.done();
    const session = issuedTokens.get(token);
    if (!session || session.expires <= Date.now() || !remaining)
      throw Error("Invalid server_list session");
    channel.serverListSession = session;
    channel.serverListToken = token;
    return {
      event: "server-list-hello-replied",
      fields: { remaining, flags, flags2 },
      response: packet(1, varint(BAD_SERVER_PING_DIFF_LIMIT)),
    };
  }
  if (
    !channel.serverListSession ||
    channel.serverListSession.expires <= Date.now()
  )
    throw Error("server_list channel is unauthenticated");
  if (opcode === 5) {
    // Join request: ID, strings x3, grant, byte-string list, uint-pair list, bools x5.
    const requestId = r.number();
    const names = [r.string(64), r.string(64), r.string(64)];
    const token = r.string(0x8000),
      remaining = r.number(Number.MAX_SAFE_INTEGER);
    r.number();
    r.number();
    const blobCount = r.number(64);
    for (let i = 0; i < blobCount; i++) r.string(1023);
    const pairCount = r.number(64);
    for (let i = 0; i < pairCount; i++) {
      r.number();
      r.number();
    }
    const flags = [];
    for (let i = 0; i < 5; i++) flags.push(r.number(1));
    r.done();
    if (!isProfileToken(token)) throw Error("Invalid game-profile grant");
    const match = matches.get(channel.serverListSession.claims.gameSessionId);
    if (match && match.expires <= Date.now())
      throw Error("Expired matchmaking assignment");
    gameServer = match?.endpoint ?? resolveGameServer(gameServer, channel.serverListSession);
    const instance = match?.instance ?? LOCAL_INSTANCE_NAME;
    // The join job replaces its matchmaking grant with this response's grant.
    // Join result: ID, ok, server ID, instance, grant, location blob, endpoint.
    const response = packet(
      6,
      Buffer.concat([
        varint(requestId),
        Buffer.from([1]),
        varint(LOCAL_SERVER_ID),
        string(instance),
        localGrant(match?.ticket ?? menuTicket(key, channel)),
        locationInstance(instance),
        gameServerEndpoint(gameServer),
      ]),
    );
    return {
      event: "server-list-join-replied",
      fields: {
        requestId,
        instance,
        names,
        remaining,
        blobCount,
        pairCount,
        flags: flags.join(""),
        gameServer: `${gameServer.address}:${gameServer.port}/type${gameServer.connectionType}`,
      },
      response,
    };
  }
  return {
    event: "server-list-operation-pending",
    fields: { opcode, bytes: body.length },
  };
}
module.exports = { handleServerList };
