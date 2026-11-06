"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { Reader, varint, string } = require("../src/wire.cjs");
const { authResponse } = require("../src/services/auth.cjs");
const { handleProfile } = require("../src/services/profile.cjs");
const { handleServerList } = require("../src/services/server-list.cjs");
const { handleMatch } = require("../src/services/match.cjs");
const { handleGroup } = require("../src/services/group.cjs");
const { ticketKey, issueTicket, verifyTicket } = require("../src/tickets.cjs");
const {
  parseGameServerEndpoints,
  gameServerForSession,
} = require("../src/services/group.cjs");

// Captured request bodies with locally issued replacement grants.
const CAPTURED_HELLO_TAIL = Buffer.from("f61b0000", "hex");
const CAPTURED_JOIN_HEAD = Buffer.from("00000000", "hex");
const CAPTURED_JOIN_TAIL = Buffer.from("fc1b000000000000000000", "hex");

let gameSessions = 0;
function session(appBuildId) {
  const tokens = new Map();
  authResponse(
    {
      claims: {
        exp: Math.floor(Date.now() / 1000) + 3600,
        userId: "00000000-0000-4000-8000-000000000031",
        profileId: "12345678-1234-5678-9012-345678901299",
        sessionId: "00000000-0000-4000-8000-000000000002",
        gameSessionId: `game-session-${++gameSessions}`,
        nameOnPlatform: "Local test",
        ...(appBuildId ? { appBuildId } : {}),
      },
      permissions: Buffer.alloc(9, 1),
      locales: [],
    },
    tokens,
    ticketKey("11".repeat(32)),
  );
  const token = tokens.keys().next().value;
  const profileChannel = {};
  handleProfile(
    0,
    Buffer.concat([string(token), varint(3600), Buffer.from([0, 0, 0])]),
    profileChannel,
    tokens,
  );
  const listed = new Reader(
    handleProfile(1, Buffer.from([0, 0]), profileChannel, tokens).response,
  );
  listed.number();
  listed.number();
  listed.number();
  listed.bytes(4);
  listed.number();
  listed.string(63);
  listed.number();
  listed.bytes(16);
  listed.number();
  listed.bytes(1);
  listed.number();
  listed.number();
  listed.string(63);
  listed.string(63);
  listed.bytes(3);
  return { tokens, token, profileToken: listed.string(1023) };
}
function body(response, opcode) {
  const r = new Reader(response);
  assert.equal(r.number() >>> 1, response.length - r.offset);
  assert.equal(r.number(), opcode);
  return r;
}
const hello = (token) => Buffer.concat([string(token), CAPTURED_HELLO_TAIL]);
const join = (profileToken) =>
  Buffer.concat([CAPTURED_JOIN_HEAD, string(profileToken), CAPTURED_JOIN_TAIL]);

function trainingAssignment() {
  const value = session("main_1963");
  const key = ticketKey("11".repeat(32));
  let request = Buffer.from(fs.readFileSync(path.join(__dirname, "fixtures/season3-practice-request.hex"), "utf8").trim(), "hex");
  for (const [from, to] of [
    ["A".repeat(43), value.token],
    ["C".repeat(64), issueTicket(key, "mm", "main_1963", value.token)],
  ]) {
    const old = string(from), offset = request.indexOf(old);
    assert(offset >= 0);
    request = Buffer.concat([request.subarray(0, offset), string(to), request.subarray(offset + old.length)]);
  }
  const endpoint = { address: "192.0.2.10", port: 20002, connectionType: 1 };
  const matches = new Map();
  const allocation = handleMatch(0, request, {}, value.tokens, { key, gameServer: endpoint, matches, practiceSessionMs: 3600000 });
  assert.equal(allocation.event, "practice-match-assigned");
  return { ...value, key, endpoint, matches };
}

function readJoin(response) {
  const r = body(response, 6);
  assert.equal(r.number(), 0);
  assert.equal(r.number(), 1);
  assert.equal(r.number(), 1);
  const instance = r.string(63), ticket = r.string(0x8000);
  assert.equal(r.number(), 3600);
  assert.equal(r.number(), 0);
  assert.equal(r.number(), 0);
  const location = new Reader(r.bytes(r.number(0x200)));
  assert.equal(location.bytes(4).readUInt32LE(), 0);
  assert.equal(location.bytes(location.bytes(4).readUInt32LE()).toString(), instance);
  assert.equal(location.bytes(location.bytes(4).readUInt32LE()).toString(), "pvp_zone");
  location.done();
  const address = r.string(63), port = r.number(0xffff), connectionType = r.number();
  r.done();
  return { instance, ticket, address, port, connectionType };
}

test("matchmaking, reopened group and server_list preserve the same training grant", () => {
  const value = trainingAssignment(), { token, tokens, matches } = value;
  const assignment = matches.get(tokens.get(token).claims.gameSessionId);
  const groupChannel = { channel: 9 };
  handleGroup(0, Buffer.concat([string(token), varint(3600), Buffer.from([0, 0, 0])]), groupChannel, tokens);
  const group = body(handleGroup(42, Buffer.alloc(32), groupChannel, tokens, {
    serverPlayToken: true, matches,
  }).response, 44);
  group.bytes(16);
  for (let i = 0; i < 2; i++) {
    assert.equal(group.string(0x8000), assignment.ticket);
    group.number(); group.number(); group.number();
  }
  assert.deepEqual(group.bytes(group.data.length - group.offset), assignment.gameInfo);
  const channel = {};
  handleServerList(0, hello(token), channel, tokens);
  const options = { matches, gameServer: { address: "127.0.0.1", port: 20009, connectionType: 1 } };
  const result = handleServerList(5, join(value.profileToken), channel, tokens, options);
  const decoded = readJoin(result.response);
  assert.equal(result.fields.instance, "practice_zone");
  assert.deepEqual(decoded, {
    instance: "practice_zone", ticket: assignment.ticket,
    address: "192.0.2.10", port: 20002, connectionType: 2,
  });
  assert(verifyTicket(value.key, decoded.ticket, "practice", "main_1963", token));
  assert.deepEqual(readJoin(handleServerList(5, join(value.profileToken), channel, tokens, options).response), decoded);
});

test("an unrelated login for the same profile keeps its own menu assignment", () => {
  const value = trainingAssignment(), other = session("main_1963"), channel = {};
  handleServerList(0, hello(other.token), channel, other.tokens);
  const decoded = readJoin(handleServerList(5, join(other.profileToken), channel, other.tokens, {
    key: value.key, matches: value.matches,
  }).response);
  assert.equal(decoded.instance, "pvp_zone");
  assert(verifyTicket(value.key, decoded.ticket, "menu", "main_1963", other.token));
  const player = decoded.ticket.split(".");
  assert.deepEqual([player[6], Buffer.from(player[7], "hex").toString()], ["12345678-1234-5678-9012-345678901299", "Local test"]);
});

test("a server-list join cannot use another player's profile grant", () => {
  const value = session("main_1963"), other = session("main_1963"), channel = {};
  const foreign = { ...other.tokens.get(other.token).claims,
    userId: "00000000-0000-4000-8000-000000000032",
    profileId: "12345678-1234-5678-9012-345678901298" };
  const profileChannel = {};
  other.tokens.set(other.token, { claims: foreign, expires: Date.now() + 60000 });
  handleProfile(0, Buffer.concat([string(other.token), varint(3600), Buffer.from([0, 0, 0])]), profileChannel, other.tokens);
  const { profileToken } = require("../src/services/profile.cjs");
  const foreignGrant = profileToken(profileChannel.profile).token;
  handleServerList(0, hello(value.token), channel, value.tokens);
  assert.throws(() => handleServerList(5, join(foreignGrant), channel, value.tokens), /Invalid game-profile grant/);
  assert.equal(readJoin(handleServerList(5, join(value.profileToken), channel, value.tokens, {
    key: ticketKey("11".repeat(32)),
  }).response).instance, "pvp_zone");
});

test("expired assignments and revoked logins cannot silently fall back to the menu", () => {
  const value = trainingAssignment(), channel = {};
  handleServerList(0, hello(value.token), channel, value.tokens);
  const assignment = value.matches.get(value.tokens.get(value.token).claims.gameSessionId), expiry = assignment.expires;
  assignment.expires = 0;
  assert.throws(() => handleServerList(5, join(value.profileToken), channel, value.tokens, { matches: value.matches }), /Expired matchmaking assignment/);
  assignment.expires = expiry;
  value.tokens.get(value.token).claims.exp = 0;
  // The real auth verifier invalidates the lease on revocation.
  Object.defineProperty(value.tokens.get(value.token), "expires", { get: () => 0 });
  assert.throws(() => handleServerList(5, join(value.profileToken), channel, value.tokens, { matches: value.matches }), /unauthenticated/);
});

test("hello replies with priv_client_auth_rsp carrying the native ping limit", () => {
  const { tokens, token } = session(),
    channel = {};
  const result = handleServerList(0, hello(token), channel, tokens);
  const r = body(result.response, 1);
  assert.equal(r.number(), 50);
  r.done();
  assert.equal(result.fields.remaining, 3574);
});
test("captured join_preferred_server request gets the 1ad000 success response", () => {
  const { tokens, token, profileToken } = session(),
    channel = {};
  handleServerList(0, hello(token), channel, tokens);
  const gameServer = { address: "127.0.0.1", port: 20002, connectionType: 1 };
  const result = handleServerList(5, join(profileToken), channel, tokens, {
    key: ticketKey("11".repeat(32)), gameServer,
  });
  assert.equal(result.fields.requestId, 0);
  assert.deepEqual(result.fields.names, ["", "", ""]);
  assert.equal(result.fields.flags, "00000");
  const r = body(result.response, 6);
  assert.equal(r.number(), 0, "request id");
  assert.equal(r.bytes(1)[0], 1, "ok");
  assert.equal(r.number(), 1, "server id");
  const instanceName = r.string(63);
  assert.equal(instanceName, "pvp_zone");
  assert.ok(r.string(0x8000).length > 0);
  assert.equal(r.number(), 3600);
  r.number();
  r.number();
  const blob = new Reader(r.bytes(r.number(0x200)));
  blob.bytes(4);
  assert.equal(
    blob.bytes(blob.bytes(4).readUInt32LE()).toString(),
    instanceName,
    "group/location descriptor and successful join must identify the same instance",
  );
  assert.equal(blob.bytes(blob.bytes(4).readUInt32LE()).toString(), "pvp_zone");
  blob.done();
  assert.equal(r.string(63), "127.0.0.1");
  assert.equal(r.number(0xffff), 20002);
  assert.equal(r.number(), 2, "zigzag connection type 1");
  r.done();
});
test("join hands each client build the endpoint of its own game server", () => {
  const endpoints = parseGameServerEndpoints(
    "main_1963=127.0.0.1:20003, s02_65=127.0.0.1:20002",
  );
  const gameServer = gameServerForSession(endpoints, {
    address: "127.0.0.1",
    port: 20009,
    connectionType: 1,
  });
  const port = (appBuildId) => {
    const { tokens, token, profileToken } = session(appBuildId),
      channel = {};
    handleServerList(0, hello(token), channel, tokens);
    return handleServerList(5, join(profileToken), channel, tokens, {
      key: ticketKey("11".repeat(32)), gameServer,
    }).fields.gameServer;
  };
  assert.equal(port("main_1963"), "127.0.0.1:20003/type1");
  assert.equal(port("s02_65"), "127.0.0.1:20002/type1");
  assert.equal(
    port(undefined),
    "127.0.0.1:20009/type1",
    "a session without a build keeps the default",
  );
  assert.throws(() => port("s03_1"), /No game server for client build s03_1/);
  assert.throws(
    () => parseGameServerEndpoints("main_1963=127.0.0.1"),
    /Invalid game-server endpoint entry/,
  );
  assert.throws(
    () => parseGameServerEndpoints("main_1963=127.0.0.1:70000"),
    /Invalid game-server port/,
  );
});
test("server_list rejects missing hello, foreign grants and malformed requests", () => {
  const { tokens, token, profileToken } = session();
  assert.throws(
    () => handleServerList(5, join(profileToken), {}, tokens),
    /unauthenticated/,
  );
  assert.throws(
    () => handleServerList(0, hello("x".repeat(43)), {}, tokens),
    /Invalid server_list session/,
  );
  const channel = {};
  handleServerList(0, hello(token), channel, tokens);
  assert.throws(
    () => handleServerList(5, join("y".repeat(43)), channel, tokens),
    /Invalid game-profile grant/,
  );
  assert.throws(
    () =>
      handleServerList(5, join(profileToken).subarray(0, -1), channel, tokens),
    /Truncated/,
  );
  assert.throws(
    () =>
      handleServerList(
        5,
        Buffer.concat([join(profileToken), Buffer.from([0])]),
        channel,
        tokens,
      ),
    /Trailing/,
  );
  assert.equal(
    handleServerList(3, Buffer.from([0]), channel, tokens).event,
    "server-list-operation-pending",
  );
});
