"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { handleMessaging } = require("../src/services/messaging.cjs");
const { string, varint } = require("../src/wire.cjs");

function hello(token = "local-test") {
  return Buffer.concat([string(token), varint(3600), varint(0), varint(0)]);
}

test("an authenticated hello and the empty register stay unanswered", () => {
  const session = { expires: Date.now() + 60000, claims: {} }, channel = {};
  const tokens = new Map([["local-test", session]]);
  const joined = handleMessaging(0, hello(), channel, tokens);
  assert.equal(joined.event, "messaging-hello-accepted");
  assert.equal(joined.response, undefined);
  assert.equal(channel.messagingSession, session);
  const registered = handleMessaging(1, Buffer.alloc(0), channel, tokens);
  assert.equal(registered.event, "messaging-register-pending");
  assert.equal(registered.response, undefined);
  assert.equal(handleMessaging(4, Buffer.alloc(2), channel, tokens).event, "messaging-operation-pending");
});

test("messaging rejects invalid sessions and malformed frames", () => {
  assert.throws(() => handleMessaging(0, hello(), {}, new Map()), /Invalid messaging session/);
  assert.throws(() => handleMessaging(0, Buffer.concat([hello(), Buffer.from([0])]), {},
    new Map([["local-test", { expires: Date.now() + 1 }]])), /Trailing/);
  assert.throws(() => handleMessaging(1, Buffer.alloc(0), {}, new Map()), /unauthenticated/);
  const channel = { messagingSession: { expires: Date.now() + 60000 } };
  assert.throws(() => handleMessaging(1, Buffer.from([0]), channel, new Map()), /Trailing/);
});
