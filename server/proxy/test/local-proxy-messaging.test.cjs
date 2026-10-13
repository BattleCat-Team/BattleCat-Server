"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { handleMessaging } = require("../src/local-proxy-messaging.cjs");
const { string, varint, Reader } = require("../src/local-proxy-auth.cjs");
function hello(token = "local-test") {
  return Buffer.concat([string(token), varint(3600), varint(0), varint(0)]);
}
function reply(result, opcode) {
  const r = new Reader(result.response);
  const size = r.number();
  assert.equal(size >>> 1, result.response.length - r.offset);
  assert.equal(r.number(), opcode);
  assert.equal(r.number(), 0);
  r.done();
}
test("authenticated messaging hello and empty register yield zero-result replies", () => {
  const session = { expires: Date.now() + 60000, claims: {} },
    channel = {};
  const tokens = new Map([["local-test", session]]);
  const joined = handleMessaging(0, hello(), channel, tokens);
  assert.equal(joined.event, "messaging-hello-replied");
  assert.equal(channel.messagingSession, session);
  reply(joined, 1);
  const registered = handleMessaging(1, Buffer.alloc(0), channel, tokens);
  assert.equal(registered.event, "messaging-registered");
  reply(registered, 2);
});
test("messaging rejects invalid sessions and malformed frames", () => {
  assert.throws(
    () => handleMessaging(0, hello(), {}, new Map()),
    /Invalid messaging session/,
  );
  assert.throws(
    () =>
      handleMessaging(
        0,
        Buffer.concat([hello(), Buffer.from([0])]),
        {},
        new Map([["local-test", { expires: Date.now() + 1 }]]),
      ),
    /Trailing/,
  );
  assert.throws(
    () => handleMessaging(1, Buffer.alloc(0), {}, new Map()),
    /unauthenticated/,
  );
  const channel = { messagingSession: { expires: Date.now() + 60000 } };
  assert.throws(
    () => handleMessaging(1, Buffer.from([0]), channel, new Map()),
    /Trailing/,
  );
});
