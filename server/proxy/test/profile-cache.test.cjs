"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { Reader, varint, string, nativeUuid } = require("../src/wire.cjs");
const { connectUserId, handleProfileCache, refreshProfilePresence } = require("../src/services/profile-cache.cjs");

const other = { userId: "aef80c8a-7ea8-4740-bfe8-0cf0726f48f7", profileId: "aef80c8a-7ea8-4740-bfe8-0cf0726f48f7", nameOnPlatform: "XDefiantPlayer" };
const own = { userId: "20f3c2fe-215b-49d9-8d15-78aa2e611ea3", profileId: "20f3c2fe-215b-49d9-8d15-78aa2e611ea3", nameOnPlatform: "Alpha" };

function tokens() {
  const expires = Date.now() + 60000;
  return new Map([["own", { claims: own, expires }], ["other", { claims: other, expires }]]);
}

const hello = (token) => Buffer.concat([string(token), varint(3600), varint(0), varint(0)]);
const subscribe = (id, subscribed = 1, kind = 2) => Buffer.concat([varint(kind), string(id), varint(subscribed)]);

test("a subscription to another player's identity returns their profile record with the name", () => {
  const issued = tokens(), channel = {};
  assert.equal(handleProfileCache(0, hello("own"), channel, issued).event, "profile-cache-hello-accepted");
  const result = handleProfileCache(1, subscribe(other.userId), channel, issued);
  assert.equal(result.event, "profile-cache-profile-sent");
  const frame = new Reader(result.response);
  frame.number(); // frame length
  assert.equal(frame.number(), 2, "profile record message");
  assert.equal(frame.number(), 0, "age");
  assert.deepEqual([frame.number(), frame.string(61)], [2, other.userId]);
  assert.equal(frame.string(63), other.profileId);
  assert.equal(frame.number(), 1 | 8);
  const details = frame.bytes(frame.number());
  frame.done();
  assert.deepEqual(details.subarray(0, 16), nativeUuid(other.profileId));
  let at = 28;
  const strings = [];
  const next = () => { const length = details.readUInt32LE(at); at += 4; const text = details.subarray(at, at + length).toString(); at += length; return text; };
  for (let n = 0; n < 4; n++) strings.push(next());
  at += 4;
  strings.push(next(), next());
  assert.equal(at, details.length);
  assert.deepEqual(strings, [other.nameOnPlatform, other.nameOnPlatform, other.nameOnPlatform, "", "", ""]);
});

test("the profile cache rejects unauthenticated channels and answers only known Uplay identities", () => {
  const issued = tokens();
  assert.throws(() => handleProfileCache(1, subscribe(other.userId), {}, issued), /unauthenticated/);
  assert.throws(() => handleProfileCache(0, hello("forged"), {}, issued), /Invalid profile cache session/);
  const channel = {};
  handleProfileCache(0, hello("own"), channel, issued);
  assert.equal(handleProfileCache(1, subscribe("00000000-0000-4000-8000-000000000001"), channel, issued).event, "profile-cache-profile-unknown");
  assert.equal(handleProfileCache(1, subscribe(other.userId, 1, 3), channel, issued).event, "profile-cache-subscription-ignored");
  assert.equal(handleProfileCache(1, subscribe(other.userId, 0), channel, issued).event, "profile-cache-unsubscribed");
  assert.throws(() => handleProfileCache(1, Buffer.concat([subscribe(other.userId), Buffer.from([0])]), channel, issued), /Trailing bytes/);
  assert.throws(() => handleProfileCache(1, subscribe("x".repeat(62)), channel, issued), /Integer bounds/);
});

test("a game-server bot's identity returns the name its profile indexes", () => {
  const issued = tokens(), channel = {};
  handleProfileCache(0, hello("own"), channel, issued);
  const bot = "b0700000-0000-4000-8000-000200000007";
  const result = handleProfileCache(1, subscribe(bot), channel, issued);
  assert.equal(result.event, "profile-cache-bot-sent");
  const frame = new Reader(result.response);
  frame.number();
  frame.number();
  frame.number();
  assert.deepEqual([frame.number(), frame.string(61)], [2, bot]);
  assert.equal(frame.string(63), bot);
  assert.ok(result.response.includes("BattleCat Bot 3"));
  // Hero names follow the twelve ally names.
  const hero = new Reader(handleProfileCache(1, subscribe("b0700000-0000-4000-8000-000c00000008"), channel, issued).response);
  hero.number();
  hero.number();
  hero.number();
  hero.number();
  hero.string(61);
  assert.equal(hero.string(63), "b0700000-0000-4000-8000-000c00000008");
  assert.equal(handleProfileCache(1, subscribe("b0700000-0000-4000-8000-ffff00000007"), channel, issued).event, "profile-cache-profile-unknown");
});

test("published group data reaches subscribers' records", () => {
  const issued = tokens(), state = { channels: new Set(), groupData: new Map() };
  const pushed = [];
  const watcher = { push: (record) => pushed.push(record) }, publisher = { push: () => assert.fail("not subscribed") };
  handleProfileCache(0, hello("own"), watcher, issued, state);
  handleProfileCache(0, hello("other"), publisher, issued, state);
  handleProfileCache(1, subscribe(other.userId), watcher, issued, state);
  const zeros = (length) => Buffer.alloc(length);
  const published = Buffer.concat([zeros(5), varint(0), zeros(32), zeros(3), varint(2), string(other.userId), varint(0), zeros(32), varint(0), varint(7)]);
  handleProfileCache(3, published, publisher, issued, state);
  handleProfileCache(3, published, publisher, issued, state);
  assert.equal(pushed.length, 1, "unchanged data is not repeated");
  assert.deepEqual(pushed[0].subarray(-published.length), published);
  assert.throws(() => handleProfileCache(3, published, watcher, issued, state), /another player/);
  const late = handleProfileCache(1, subscribe(other.userId), watcher, issued, state);
  assert.deepEqual(late.response, pushed[0]);
  refreshProfilePresence(state.channels, state.groupData);
  assert.deepEqual(pushed, [late.response, late.response]);
  state.channels.delete(publisher);
  refreshProfilePresence(state.channels, state.groupData);
  assert.equal(pushed.length, 2, "a disconnected publisher no longer refreshes presence");
});

test("Ubisoft Connect friend user IDs resolve to the player's profile record and live group data", () => {
  const issued = tokens(), state = { channels: new Set(), groupData: new Map() };
  const friendId = connectUserId(other.userId);
  const pushed = [];
  const watcher = { push: (record) => pushed.push(record) }, publisher = { push: () => assert.fail("not subscribed") };
  handleProfileCache(0, hello("own"), watcher, issued, state);
  handleProfileCache(0, hello("other"), publisher, issued, state);
  const initial = handleProfileCache(1, subscribe(friendId), watcher, issued, state);
  assert.equal(initial.event, "profile-cache-profile-sent");
  const frame = new Reader(initial.response);
  frame.number();
  assert.equal(frame.number(), 2);
  assert.equal(frame.number(), 0);
  assert.deepEqual([frame.number(), frame.string(61)], [2, friendId]);
  assert.equal(frame.string(63), other.profileId);
  const zeros = (length) => Buffer.alloc(length);
  const published = Buffer.concat([zeros(5), varint(0), zeros(32), zeros(3), varint(2), string(other.userId), varint(0), zeros(32), varint(0), varint(7)]);
  handleProfileCache(3, published, publisher, issued, state);
  assert.equal(pushed.length, 1);
  assert.deepEqual(pushed[0].subarray(-published.length), published);
  refreshProfilePresence(state.channels, state.groupData);
  assert.equal(pushed.length, 2);
});
