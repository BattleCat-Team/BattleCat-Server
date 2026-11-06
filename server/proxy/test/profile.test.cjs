"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { lz4Literal, lz4Decode } = require("../src/lz4.cjs");
const { Reader, varint, string } = require("../src/wire.cjs");
const { authResponse } = require("../src/services/auth.cjs");
const {
  handleProfile,
  profileToken,
} = require("../src/services/profile.cjs");
test("LZ4 history survives across consecutive profile channel frames", () => {
  const seed = Buffer.from("profile_client/revival-local-profile");
  const first = lz4Literal(seed);
  const secondBlock = Buffer.from([0x0f, seed.length, 0, seed.length - 19]);
  const header = Buffer.alloc(2);
  header.writeUInt16LE(secondBlock.length);
  const data = Buffer.concat([first, header, secondBlock]);
  let offset = 0,
    history = Buffer.alloc(0);
  const decoded = [];
  while (offset < data.length) {
    const size = data.readUInt16LE(offset) & 8191;
    const block = data.subarray(offset + 2, offset + 2 + size);
    const output = lz4Decode(block, history);
    decoded.push(output);
    history = Buffer.concat([history, output]).subarray(-65536);
    offset += size + 2;
  }
  assert.throws(() => lz4Decode(secondBlock), /match out of bounds/);
  assert.deepEqual(decoded, [seed, seed]);
});
test("dictionary matches can continue into overlapping output; malformed offsets rejected", () => {
  assert.equal(
    lz4Decode(Buffer.from([4, 3, 0]), Buffer.from("abc")).toString(),
    "abcabcab",
  );
  for (const bad of [[0, 0, 0], [0, 4, 0], [0, 3], [0xf0]])
    assert.throws(() => lz4Decode(Buffer.from(bad), Buffer.from("abc")));
});
function account(tokenLimit) {
  const tokens = new Map(),
    channel = {};
  authResponse(
    {
      claims: {
        exp: Math.floor(Date.now() / 1000) + 3600,
        userId: "00000000-0000-4000-8000-000000000029",
        profileId: "12345678-1234-5678-9012-345678901234",
        sessionId: "00000000-0000-4000-8000-000000000001",
        nameOnPlatform: "Local test",
      },
      permissions: Buffer.alloc(9, 1),
      locales: [],
    },
    tokens,
    Buffer.alloc(32),
    tokenLimit,
  );
  const token = tokens.keys().next().value;
  const hello = Buffer.concat([
    string(token),
    varint(3600),
    Buffer.from([0, 0, 0]),
  ]);
  handleProfile(0, hello, channel, tokens);
  return { tokens, channel, hello };
}

test("hosted proxies can retain more sessions than the local diagnostic limit", () => {
  const tokens = new Map();
  const login = { claims: { exp: Math.floor(Date.now() / 1000) + 3600, userId: "00000000-0000-4000-8000-000000000029",
    profileId: "12345678-1234-5678-9012-345678901234", sessionId: "00000000-0000-4000-8000-000000000001",
    nameOnPlatform: "Friend" }, permissions: Buffer.alloc(9, 1), locales: [] };
  const key = Buffer.alloc(32);
  const player = i => ({ ...login, claims: { ...login.claims, userId: String(i), gameSessionId: String(i) } });
  for (let i = 0; i < 32; i++) authResponse(player(i), tokens, key, 64);
  assert.equal(tokens.size, 64);
  assert.throws(() => authResponse(player(32), tokens, key, 64), /Session token limit/);
  assert.throws(() => authResponse(login, tokens, key, NaN), /Invalid session token limit/);
});
test("a new game start of the same player replaces its earlier login tokens", () => {
  const tokens = new Map();
  const claims = { exp: Math.floor(Date.now() / 1000) + 86400, userId: "00000000-0000-4000-8000-000000000029",
    profileId: "12345678-1234-5678-9012-345678901234", sessionId: "00000000-0000-4000-8000-000000000001",
    nameOnPlatform: "Friend", gameSessionId: "first" };
  const login = (gameSessionId) => ({ claims: { ...claims, gameSessionId }, permissions: Buffer.alloc(9, 1), locales: [] });
  const key = Buffer.alloc(32);
  authResponse(login("first"), tokens, key);
  const firstTokens = [...tokens.keys()];
  authResponse(login("first"), tokens, key);
  assert.deepEqual([...tokens.keys()], firstTokens);
  authResponse(login("second"), tokens, key);
  assert.ok(firstTokens.every(token => !tokens.has(token)));
  assert.deepEqual([...tokens.values()].map((session) => session.claims.gameSessionId), ["second", "second"]);
});
function replyReader(result, opcode) {
  const r = new Reader(result.response);
  const length = r.number();
  assert.equal(length >>> 1, result.response.length - r.offset);
  assert.equal(r.number(), opcode);
  return r;
}
test("captured list/create requests retain the bootstrapped local profile GPID", () => {
  const { tokens, channel } = account();
  const initial = handleProfile(1, Buffer.from([0, 0]), channel, tokens);
  assert.equal(initial.fields.profileCount, 1);
  const created = handleProfile(5, Buffer.from([0, 1, 1]), channel, tokens);
  const r = replyReader(created, 6);
  assert.equal(r.number(), 0);
  r.bytes(2);
  r.string(63);
  r.number();
  assert.equal(r.number(), 0);
  const id = r.bytes(16);
  assert.equal(id.toString("hex"), "78563412341278569012345678901234");
  const again = handleProfile(5, Buffer.from([0, 1, 1]), channel, tokens);
  const ra = replyReader(again, 6);
  ra.number();
  ra.bytes(2);
  ra.string(63);
  ra.number();
  ra.number();
  assert.deepEqual(ra.bytes(16), id);
  const listed = handleProfile(
    1,
    Buffer.concat([varint(301), varint(0)]),
    channel,
    tokens,
  );
  assert.equal(listed.fields.profileCount, 1);
  assert.equal(replyReader(listed, 2).number(), 301);
  const filtered = handleProfile(
    1,
    Buffer.concat([varint(302), varint(1), Buffer.alloc(16)]),
    channel,
    tokens,
  );
  assert.equal(filtered.fields.profileCount, 0);
});
test("profile service rejects another connection, expired sessions, truncation and trailing bytes", () => {
  const { tokens, channel, hello } = account();
  assert.throws(
    () => handleProfile(0, hello, {}, new Map()),
    /Invalid profile session/,
  );
  assert.throws(
    () => handleProfile(1, Buffer.from([0, 0]), {}, tokens),
    /unauthenticated/,
  );
  assert.throws(
    () => handleProfile(5, Buffer.from([0, 1]), channel, tokens),
    /Truncated/,
  );
  assert.throws(
    () => handleProfile(5, Buffer.from([0, 2, 0]), channel, tokens),
    /bounds/,
  );
  assert.throws(
    () => handleProfile(1, Buffer.from([0, 0, 99]), channel, tokens),
    /Trailing/,
  );
  Object.defineProperty(channel.profileSession, "expires", { value: Date.now() - 1 });
  assert.throws(
    () => handleProfile(1, Buffer.from([0, 0]), channel, tokens),
    /unauthenticated/,
  );
});
test("profile descriptors carry the native 1abc20 token grant", () => {
  const { tokens, channel } = account();
  const listed = handleProfile(
    1,
    Buffer.concat([varint(7), varint(0)]),
    channel,
    tokens,
  );
  const r = replyReader(listed, 2);
  assert.equal(r.number(), 7);
  r.bytes(4);
  r.number();
  r.string(63);
  assert.equal(r.number(), 1);
  r.bytes(16);
  r.number();
  r.bytes(1);
  r.number();
  r.number();
  r.string(63);
  r.string(63);
  r.bytes(2);
  assert.equal(r.bytes(1)[0], 1, "hasToken");
  const token = r.string(1023);
  assert.ok(token.length >= 32);
  const lifetime = r.number();
  assert.ok(lifetime > 3500 && lifetime <= 3600, "the grant lasts as long as the login session");
  assert.equal(r.number(), 0);
  assert.equal(r.number(), 0);
  r.done();
});
test("profile token is stable until shortly before expiry, then renewed", () => {
  const profile = {};
  const now = 1_000_000, expires = now + 86400 * 1000;
  const first = profileToken(profile, expires, now);
  assert.equal(profileToken(profile, expires, now + 1000).token, first.token);
  assert.equal(profileToken(profile, expires, now + 1000).remaining, 86399);
  assert.equal(profileToken(profile, expires + 5000, now + 1000).remaining, 86404, "a later login extends the grant");
  assert.notEqual(
    profileToken(profile, expires + 86400 * 1000, expires + 5000 - 30000).token,
    first.token,
  );
});
