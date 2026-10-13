"use strict";
const { Reader, varint, string, packet } = require("./local-proxy-auth.cjs");

const ZERO_GUID = Buffer.alloc(16);

function guid(value) {
  if (
    typeof value !== "string" ||
    !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu.test(value)
  )
    throw Error("Invalid local party GUID");
  // Native UUID structs use little-endian fields.
  const hex = value.replace(/-/g, "");
  return Buffer.from(
    hex.slice(0, 8).match(/../g).reverse().join("") +
      hex.slice(8, 12).match(/../g).reverse().join("") +
      hex.slice(12, 16).match(/../g).reverse().join("") +
      hex.slice(16),
    "hex",
  );
}

function rawString(value) {
  const bytes = Buffer.from(value, "utf8");
  if (bytes.length > 0xffffffff) throw Error("Raw string too long");
  const length = Buffer.alloc(4);
  length.writeUInt32LE(bytes.length);
  return Buffer.concat([length, bytes]);
}

function localGrant(value) {
  return Buffer.concat([string(value), varint(3600), varint(0), varint(0)]);
}

function localMatchSettings() {
  // MatchSettings fields must follow the native parser order, including empty values.
  return Buffer.concat([
    // The typed ID is followed by a separate uint8 before the doubles.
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

// Connection type 1 = Keel, 2 = legacy, 0 = no client.
const DEFAULT_GAME_SERVER = {
  address: "127.0.0.1",
  port: 20002,
  connectionType: 1,
};
// Group and server_list must name the same instance or the client queues another join.
const LOCAL_INSTANCE_NAME = "pvp_zone";

function zigzag(value) {
  if (!Number.isSafeInteger(value) || value < -0x80000000 || value > 0x7fffffff)
    throw Error("Invalid int32");
  return varint(value >= 0 ? value * 2 : -value * 2 - 1);
}

function gameServerEndpoint({
  address,
  port,
  connectionType,
} = DEFAULT_GAME_SERVER) {
  // GameInfo endpoint: address bytes (<64), uint16 port, zigzag int32 connection type.
  const bytes = Buffer.from(address, "utf8");
  if (bytes.length >= 64 || bytes.includes(0))
    throw Error("Invalid game-server address");
  if (!Number.isInteger(port) || port < 0 || port > 0xffff)
    throw Error("Invalid game-server port");
  return Buffer.concat([
    varint(bytes.length),
    bytes,
    varint(port),
    zigzag(connectionType),
  ]);
}

// Route appBuildId from the session ticket to its compatible game-server listener.
function parseGameServerEndpoints(
  text,
  connectionType = DEFAULT_GAME_SERVER.connectionType,
) {
  const endpoints = new Map();
  for (const entry of String(text || "")
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean)) {
    const match = /^([A-Za-z0-9_.-]{1,64})=([^:=\s]+):(\d{1,5})$/u.exec(entry);
    if (!match) throw Error(`Invalid game-server endpoint entry: ${entry}`);
    const endpoint = {
      address: match[2],
      port: Number(match[3]),
      connectionType,
    };
    gameServerEndpoint(endpoint);
    endpoints.set(match[1], endpoint);
  }
  return endpoints;
}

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

function locationInstance(name = LOCAL_INSTANCE_NAME) {
  // Location blob: uint32 proxy ID, then raw instance name and type strings.
  const blob = Buffer.concat([
    Buffer.alloc(4),
    rawString(name),
    rawString("pvp_zone"),
  ]);
  return Buffer.concat([varint(blob.length), blob]);
}

function localGameInfo(profileGuid, gameServer = DEFAULT_GAME_SERVER, instance = LOCAL_INSTANCE_NAME) {
  // GameInfo begins with the location blob; field order must match the native parser.
  return Buffer.concat([
    locationInstance(instance),
    gameServerEndpoint(gameServer),
    profileGuid,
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

function serverPlayTokenResponse(
  request,
  partyGuid = ZERO_GUID,
  gameServer = DEFAULT_GAME_SERVER,
  match = undefined,
) {
  if (!Buffer.isBuffer(request) || request.length !== 32)
    throw Error("Invalid server-token request");
  if (!Buffer.isBuffer(partyGuid) || partyGuid.length !== 16)
    throw Error("Invalid local party GUID");
  const profileGuid = request.subarray(16, 32);
  const body = Buffer.concat([
    partyGuid,
    localGrant(match?.ticket ?? "revival-local-server-ticket"),
    localGrant(match?.ticket ?? "revival-local-match-ticket"),
    match?.gameInfo ?? localGameInfo(profileGuid, gameServer),
  ]);
  return packet(44, body);
}

function handleGroup(
  opcode,
  body,
  channel,
  issuedTokens,
  {
    serverPlayToken = false,
    partyGuid = ZERO_GUID,
    gameServer = DEFAULT_GAME_SERVER,
    assignments = new Map(),
    latestChannel = channel.channel,
    matches = new Map(),
  } = {},
) {
  if (opcode === 0) {
    const r = new Reader(body);
    const token = r.string(1023),
      remaining = r.number(Number.MAX_SAFE_INTEGER);
    const flags = r.number(),
      flags2 = r.number(),
      option = r.number(1);
    r.done();
    const session = issuedTokens.get(token);
    if (!session || session.expires <= Date.now() || !remaining)
      throw Error("Invalid group session");
    channel.groupSession = session;
    channel.groupToken = token;
    return {
      event: "group-hello-replied",
      fields: { remaining, flags, flags2, option },
      response: packet(1, varint(0)),
    };
  }
  if (!channel.groupSession || channel.groupSession.expires <= Date.now())
    throw Error("Group channel is unauthenticated");
  if (opcode === 42 && serverPlayToken) {
    if (!Buffer.isBuffer(body) || body.length !== 32)
      throw Error("Invalid server-token request");
    const match = matches.get(channel.groupToken);
    if (match && match.expires <= Date.now())
      return { event: "group-match-assignment-expired", fields: {} };
    gameServer = match?.endpoint ?? resolveGameServer(gameServer, channel.groupSession);
    const fields = {
      partyGuid: body.subarray(0, 16).toString("hex"),
      profileGuid: body.subarray(16, 32).toString("hex"),
      gameServer: `${gameServer.address}:${gameServer.port}/type${gameServer.connectionType}`,
      instance: match?.instance ?? LOCAL_INSTANCE_NAME,
    };
    // Push once to each channel open at assignment time; replay starts another join job.
    const key = `${channel.groupToken}:${fields.partyGuid}:${fields.profileGuid}:${fields.gameServer}`;
    let assignment = assignments.get(key);
    if (!assignment || assignment.ticket !== match?.ticket)
      assignments.set(
        key,
        (assignment = { latestChannel, delivered: new Set(), ticket: match?.ticket }),
      );
    if (
      !(channel.channel <= assignment.latestChannel) ||
      assignment.delivered.has(channel.channel)
    )
      return {
        event: "group-server-play-token-already-assigned",
        fields: { ...fields, assignedThroughChannel: assignment.latestChannel },
      };
    assignment.delivered.add(channel.channel);
    // The party ID must match the request or the client rejects the token.
    const response = serverPlayTokenResponse(
      body,
      body.subarray(0, 16),
      gameServer,
      match,
    );
    return {
      event: "group-server-play-token-replied",
      fields: { ...fields, bytes: response.length },
      response,
    };
  }
  return {
    event: "group-operation-pending",
    fields: { opcode, bytes: body.length },
  };
}
function scheduleGroupRequest(
  opcode,
  body,
  channel,
  issuedTokens,
  getOptions,
  {
    delayMs = 0,
    isActive = () => true,
    onResult,
    onError,
    schedule = setTimeout,
  },
) {
  const processRequest = () => {
    if (!isActive()) return;
    try {
      onResult(handleGroup(opcode, body, channel, issuedTokens, getOptions()));
    } catch (error) {
      onError(error);
    }
  };
  // Resolve the cohort after the delay so late-opening startup channels are included.
  if (opcode === 42 && delayMs) schedule(processRequest, delayMs);
  else processRequest();
}
module.exports = {
  guid,
  handleGroup,
  scheduleGroupRequest,
  serverPlayTokenResponse,
  gameServerEndpoint,
  parseGameServerEndpoints,
  gameServerForSession,
  resolveGameServer,
  locationInstance,
  localGameInfo,
  localGrant,
  DEFAULT_GAME_SERVER,
  LOCAL_INSTANCE_NAME,
};
