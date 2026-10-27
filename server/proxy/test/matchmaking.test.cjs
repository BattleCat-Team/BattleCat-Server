"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { Reader, string, varint } = require("../src/wire.cjs");
const { handleGroup } = require("../src/services/group.cjs");
const { parseMatchRequest, handleMatch } = require("../src/services/match.cjs");
const { ticketKey, issueTicket, verifyTicket } = require("../src/tickets.cjs");
const { parseGameServerEndpoints, gameServerForSession } = require("../src/services/group.cjs");
const captured = Buffer.from(fs.readFileSync(path.join(__dirname, "fixtures/season3-practice-request.hex"), "utf8").trim(), "hex");
const key = ticketKey("11".repeat(32));
const season2Request = Buffer.from(fs.readFileSync(path.join(__dirname, "fixtures/season2-practice-request.hex"), "utf8").trim(), "hex");

test("Season 2 requests use the shorter native tail and cannot fall back to another build", () => {
  const request = parseMatchRequest(season2Request, "s02_65");
  assert.equal(request.playlists[0].name, "Practice_Zone");
  assert.equal(request.map, null);
  assert.equal(request.mode, null);
  assert.equal(request.custom, 0);
  for (let i = 0; i < season2Request.length; i++)
    assert.throws(() => parseMatchRequest(season2Request.subarray(0, i), "s02_65"));
  assert.throws(() => parseMatchRequest(season2Request, "main_1963"), /Truncated/);
  assert.throws(() => parseMatchRequest(captured, "s02_65"), /Trailing/);
  assert.throws(() => parseMatchRequest(season2Request, "unrecognized"), /Unsupported/);
});

test("the captured native practice request decodes completely", () => {
  const request = parseMatchRequest(captured, "main_1963");
  assert.equal(request.authentication.token, "A".repeat(43));
  assert.equal(request.service.token, "B".repeat(43));
  assert.equal(request.participants.length, 1);
  assert.equal(request.participants[0].identityType, 2);
  assert.equal(request.participants[0].token.token, "C".repeat(64));
  assert.equal(request.playlists[0].name, "Practice_Zone");
  assert.equal(request.exclusions[0].toString("hex"), "1d4b7a61bb34d0eb0924682c4b400600");
  assert.equal(request.timeout, 0xffffffff);
  assert.equal(request.first, 31);
  assert.equal(request.second, 201);
  for (let i = 0; i < captured.length; i++) assert.throws(() => parseMatchRequest(captured.subarray(0, i), "main_1963"));
  assert.throws(() => parseMatchRequest(Buffer.concat([captured, Buffer.from([0])]), "main_1963"), /Trailing/);
});

test("match tickets bind purpose, client build, login session and server key", () => {
  const now = 1791590000;
  const rustFixture = "xdr.mm.main_1963.1791593600.22222222222222222222222222222222.b113f917e82e1132bbeace48ec28ec4ab027dd6444c7e336d3ce0d9e694c4c5c...0514e0256967f8f04d73b423d8b7ff6ba5d85e59c8441d0ea63e0edd18621c02";
  assert(verifyTicket(key, rustFixture, "mm", "main_1963", "test-authentication", now));
  const ticket = issueTicket(key, "mm", "main_1963", "authentication", undefined, now);
  assert(verifyTicket(key, ticket, "mm", "main_1963", "authentication", now));
  assert(!verifyTicket(key, ticket, "practice", "main_1963", "authentication", now));
  assert(!verifyTicket(key, ticket, "mm", "s02_65", "authentication", now));
  assert(!verifyTicket(key, ticket, "mm", "main_1963", "someone-else", now));
  assert(!verifyTicket(Buffer.alloc(32), ticket, "mm", "main_1963", "authentication", now));
  assert(!verifyTicket(key, ticket, "mm", "main_1963", "authentication", now + 3600));
  assert(!verifyTicket(key, ticket.replace("main_1963", "s02_65"), "mm", "s02_65", "authentication", now));
  assert.throws(() => ticketKey(""), /Start-Server.bat/);
});

function requestWithTicket(ticket) {
  const target = Buffer.from("C".repeat(64));
  const start = captured.indexOf(target) - 1;
  return Buffer.concat([captured.subarray(0, start), string(ticket), captured.subarray(start + 65)]);
}

function setup() {
  const claims = { appBuildId: "main_1963", sessionId: "test-session", gameSessionId: "game-session-a",
    profileId: "12345678-1234-5678-9012-345678901234", nameOnPlatform: "Local test" };
  const session = { claims, expires: Date.now() + 3600000 };
  const tokens = new Map([["A".repeat(43), session]]);
  const ticket = issueTicket(key, "mm", claims.appBuildId, "A".repeat(43));
  return { tokens, body: requestWithTicket(ticket), options: { key, practiceSessionMs: 3600000,
    gameServer: { address: "192.0.2.10", port: 20002, connectionType: 1 } } };
}

test("an authenticated Season 2 client receives a Practice assignment on its own endpoint", () => {
  const { tokens, options } = setup();
  tokens.get("A".repeat(43)).claims.appBuildId = "s02_65";
  const ticket = issueTicket(key, "mm", "s02_65", "A".repeat(43));
  const marker = season2Request.indexOf(Buffer.from("C".repeat(64))) - 1;
  const body = Buffer.concat([season2Request.subarray(0, marker), string(ticket), season2Request.subarray(marker + 65)]);
  options.gameServer = gameServerForSession(parseGameServerEndpoints("main_1963=192.0.2.10:20002,s02_65=192.0.2.10:20003"));
  const result = handleMatch(0, body, {}, tokens, options);
  assert.equal(result.event, "practice-match-assigned");
  assert.equal(result.fields.build, "s02_65");
  const wire = new Reader(result.response);
  const ack = frame(wire, 1);
  assert.equal(ack.number(), 0);
  ack.done();
  const assignment = frame(wire, 3);
  assert(verifyTicket(key, assignment.string(32768), "practice", "s02_65", "A".repeat(43)));
  assert.equal(options.gameServer(tokens.get("A".repeat(43))).port, 20003);
});

function frame(reader, opcode) {
  const body = new Reader(reader.bytes(reader.number() >>> 1));
  assert.equal(body.number(), opcode);
  return body;
}

test("a verified practice request receives native acknowledgement and assignment", () => {
  const { tokens, body, options } = setup();
  const result = handleMatch(0, body, {}, tokens, options);
  assert.equal(result.event, "practice-match-assigned");
  const wire = new Reader(result.response);
  const ack = frame(wire, 1);
  assert.equal(ack.number(), 0);
  ack.done();
  const match = frame(wire, 3);
  for (let i = 0; i < 2; i++) {
    const ticket = match.string(32768);
    assert(verifyTicket(key, ticket, "practice", "main_1963", "A".repeat(43)));
    assert.equal(match.number(), 3600);
    assert.equal(match.number(), 0);
    assert.equal(match.number(), 0);
  }
  assert.equal(match.string(32768), "");
  assert.equal(match.number(), 0);
  assert.equal(match.number(), 0);
  assert.equal(match.number(), 0);
  const location = match.bytes(match.number());
  assert(location.includes(Buffer.from("practice_zone")));
  assert.equal(match.string(63), "192.0.2.10");
  assert.equal(match.number(), 20002);
  assert.equal(match.number(), 2);
  wire.done();
});

test("expired, unrelated or fabricated grants never receive a server assignment", () => {
  for (const mutation of [
    s => s.tokens.clear(),
    s => s.tokens.get("A".repeat(43)).expires = 0,
    s => s.body = requestWithTicket("fabricated"),
    s => s.body = requestWithTicket(issueTicket(key, "mm", "s02_65", "A".repeat(43))),
    s => s.body = requestWithTicket(issueTicket(key, "mm", "main_1963", "other-session")),
  ]) {
    const setupValue = setup();
    mutation(setupValue);
    const result = handleMatch(0, setupValue.body, {}, setupValue.tokens, setupValue.options);
    assert.equal(result.event, "match-request-rejected");
    const wire = new Reader(result.response), reply = frame(wire, 1);
    assert.equal(reply.number(), 1);
    reply.done(); wire.done();
  }
});

test("solo practice cannot allocate a server for a remote group", () => {
  const setupValue = setup();
  const groupOffset = setupValue.body.indexOf(Buffer.from("default")) - 33;
  assert.equal(setupValue.body.subarray(groupOffset, groupOffset + 16).toString("hex"), "0".repeat(32));
  setupValue.body[groupOffset] = 1;
  const result = handleMatch(0, setupValue.body, {}, setupValue.tokens, setupValue.options);
  assert.equal(result.event, "match-request-rejected");
  assert.equal(result.fields.reason, "unsupported-playlist-or-party");
});

test("group channels reopened after matchmaking receive the same authenticated training assignment", () => {
  const value = setup(), matches = new Map(), assignments = new Map();
  value.options.matches = matches;
  const request = Buffer.alloc(32);
  const channels = new Map();
  function ask(id, latestChannel, token = "A".repeat(43)) {
    let channel = channels.get(id);
    if (!channel) {
      channel = { channel: id };
      const hello = Buffer.concat([string(token), varint(3600), Buffer.from([0, 0, 0])]);
      handleGroup(0, hello, channel, value.tokens);
      channels.set(id, channel);
    }
    return handleGroup(42, request, channel, value.tokens, {
      serverPlayToken: true, assignments, matches, latestChannel, gameServer: value.options.gameServer,
    });
  }
  assert(ask(4, 5).response);
  assert(ask(5, 5).response);
  assert.equal(ask(6, 6).response, undefined);
  const allocation = handleMatch(0, value.body, {}, value.tokens, value.options);
  const wire = new Reader(allocation.response);
  frame(wire, 1);
  const match = frame(wire, 3);
  for (let i = 0; i < 3; i++) {
    match.string(32768); match.number(); match.number(); match.number();
  }
  const expectedGameInfo = match.bytes(match.data.length - match.offset);
  assert.deepEqual(expectedGameInfo, matches.get("game-session-a").gameInfo);
  for (const id of [9, 10]) {
    const result = ask(id, 10);
    assert.equal(result.fields.instance, "practice_zone");
    const group = frame(new Reader(result.response), 44);
    assert.deepEqual(group.bytes(16), request.subarray(0, 16));
    for (let i = 0; i < 2; i++) {
      assert.equal(group.string(32768), matches.get("game-session-a").ticket);
      group.number(); group.number(); group.number();
    }
    assert.deepEqual(group.bytes(group.data.length - group.offset), expectedGameInfo);
    group.done();
  }
  assert.equal(ask(10, 11).response, undefined);
  assert.equal(ask(11, 11).response, undefined);
  // The hourly refresh logs the running game in again with a new token but the same game session.
  value.tokens.set("refreshed-login", { claims: { gameSessionId: "game-session-a" }, expires: Date.now() + 60000 });
  assert.equal(ask(12, 12, "refreshed-login").fields.instance, "practice_zone");
  value.tokens.set("another-login", { claims: { gameSessionId: "game-session-b" }, expires: Date.now() + 60000 });
  assert.equal(ask(14, 14, "another-login").fields.instance, "pvp_zone");
  matches.get("game-session-a").expires = 0;
  assert.equal(ask(15, 15).event, "group-match-assignment-expired");
});
