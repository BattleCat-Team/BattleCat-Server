"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join: pathJoin } = require("node:path");
const { Chat } = require("../src/services/chat.cjs");
const { string, varint, lease } = require("../src/wire.cjs");

const match = "00000000-0000-4000-8000-000000000001";
const otherMatch = "00000000-0000-4000-8000-000000000002";
const room = type => `system_${type}_${match}`;
const join = (name, token) => Buffer.concat([string(name), lease(token, 3600), varint(0)]);
const publish = (name, text, extra = "") => Buffer.concat([string(name), string(text), string(text), string(extra), varint(0)]);

function setup() {
  let now = 1000;
  const banned = new Map();
  const issuedTokens = new Map(), matches = new Map(), chatLogs = [];
  const chat = new Chat({ issuedTokens, matches, clock: () => now, logChat: entry => chatLogs.push(entry),
    bannedUntil: profile => banned.get(profile) ?? 0 });
  function player(id, team, matchId = match) {
    const token = "login-" + id;
    const claims = { userId: `00000000-0000-4000-8000-${id.padStart(12, "0")}`,
      profileId: `00000000-0000-4000-9000-${id.padStart(12, "0")}`, gameSessionId: id, nameOnPlatform: "Player " + id };
    const session = { claims, expires: 100000 };
    issuedTokens.set(token, session);
    matches.set(id, { expires: 100000, profile: claims.profileId, match: { id: matchId, team } });
    return { token, session, messages: [], push(message) { this.messages.push(message); } };
  }
  return { chat, player, issuedTokens, matches, chatLogs, banned, advance(ms) { now += ms; } };
}

test("native chat publication reaches only subscribed teammates with the verified sender", () => {
  const { chat, player } = setup();
  const owner = player("1", 0), ally = player("2", 0), enemy = player("3", 1);
  for (const [peer, type] of [[owner, "qcA"], [ally, "qcA"], [enemy, "qcB"]])
    chat.handle(0, join(room(type), peer.token), peer);
  owner.session.claims.nameOnPlatform = "Alpha";
  assert.equal(chat.handle(2, publish(room("qcA"), "Nice Work!"), owner).fields.recipients, 2);
  assert.equal(enemy.messages.length, 0);
  const broadcast = readFileSync(pathJoin(__dirname, "fixtures/season3-chat-broadcast.hex"), "utf8").trim();
  assert.deepEqual(owner.messages, [Buffer.from(broadcast, "hex")]);
  assert.deepEqual(ally.messages, owner.messages);
});

test("match chat permits opposing players while team channels reject foreign matches and teams", () => {
  const { chat, player } = setup();
  const a = player("1", 0), b = player("2", 1), foreign = player("3", 0, otherMatch);
  for (const peer of [a, b]) chat.handle(0, join(room("pvpAll"), peer.token), peer);
  assert.equal(chat.handle(2, publish(room("pvpAll"), "hello"), a).fields.recipients, 2);
  for (const name of [room("qcB"), room("pvpB"), `system_qcA_${otherMatch}`])
    assert.equal(chat.handle(0, join(name, a.token), a).event, "chat-subscription-denied");
  assert.equal(chat.handle(0, join(room("pvpAll"), foreign.token), foreign).event, "chat-subscription-denied");
  assert.equal(chat.handle(2, publish(room("qcA"), "unjoined"), a).event, "chat-publication-denied");
  assert.deepEqual([...a.chatRooms], [room("pvpAll")]);
  assert.equal(foreign.chatRooms, undefined);
});

test("native quick-chat channel names preserve team and match boundaries", () => {
  const { chat, player } = setup();
  const id = "abcdef01-2345-4abc-8def-0123456789ab";
  const a = player("1", 0, id), b = player("2", 0, id), enemy = player("3", 1, id), foreign = player("4", 0);
  const name = "system_qcA_ABCDEF01-2345-4ABC-8DEF0123456789AB";
  for (const peer of [a, b]) assert.equal(chat.handle(0, join(name, peer.token), peer).event, "chat-joined");
  for (const peer of [enemy, foreign]) assert.equal(chat.handle(0, join(name, peer.token), peer).event, "chat-subscription-denied");
  assert.equal(chat.handle(2, publish(name, "Nice Work!"), a).fields.recipients, 2);
  assert.deepEqual(b.messages, a.messages);
});

test("channel close, match departure, team changes and revoked sessions end publication rights", () => {
  for (const change of ["close", "leave", "team", "revoke"]) {
    const { chat, player, matches } = setup();
    const a = player("1", 0), b = player("2", 0);
    for (const peer of [a, b]) chat.handle(0, join(room("pvpA"), peer.token), peer);
    if (change === "close") chat.close(a);
    if (change === "leave") matches.delete("1");
    if (change === "team") matches.get("1").match.team = 1;
    if (change === "revoke") a.session.expires = 0;
    assert.equal(chat.handle(2, publish(room("pvpA"), "rejected"), a).event, "chat-publication-denied");
    assert.equal(b.messages.length, 0);
  }
});

test("delivered chat is logged with its text while denied and rate-limited sends are not", () => {
  const { chat, player, chatLogs, advance } = setup();
  const a = player("1", 0), b = player("2", 0);
  for (const peer of [a, b]) chat.handle(0, join(room("qcA"), peer.token), peer);
  chat.handle(2, publish(room("qcA"), "hello team"), a);
  chat.handle(2, publish(room("qcA"), "too fast"), a); // rate-limited
  chat.handle(2, publish(room("pvpB"), "unjoined"), a); // publication-denied
  assert.deepEqual(chatLogs, [{ room: room("qcA"), profile: a.session.claims.profileId, player: "Player 1", recipients: 2, text: "hello team" }]);
  advance(250);
  chat.handle(2, publish(room("qcA"), "again"), a);
  assert.equal(chatLogs.length, 2);
  assert.equal(chatLogs[1].text, "again");
});

test("a chat ban drops a player's messages and tells only them", () => {
  const { chat, player, chatLogs, banned, advance } = setup();
  const a = player("1", 0), b = player("2", 0);
  for (const peer of [a, b]) chat.handle(0, join(room("pvpAll"), peer.token), peer);
  const { profileId } = a.session.claims;
  banned.set(profileId, Date.parse("2027-01-02T12:30:00Z") / 1000);
  assert.equal(chat.handle(2, publish(room("pvpAll"), "insult"), a).event, "chat-banned");
  assert.equal(b.messages.length, 0);
  assert.equal(a.messages.length, 1);
  assert.match(a.messages[0].toString("latin1"), /banned from chat until 2027-01-02 12:30 UTC/u);
  assert.ok(!a.messages[0].includes("insult"));
  assert.deepEqual(chatLogs, [{ room: room("pvpAll"), profile: profileId, player: "Player 1", recipients: 0, text: "insult", blocked: true }]);
  assert.equal(chat.handle(2, publish(room("pvpAll"), "again"), a).event, "chat-rate-limited");
  assert.equal(chat.handle(2, publish(room("pvpAll"), "hello"), b).fields.recipients, 2, "a banned player still reads chat");
  banned.delete(profileId);
  advance(250);
  assert.equal(chat.handle(2, publish(room("pvpAll"), "sorry"), a).fields.recipients, 2);
});

test("chat rejects malformed messages and bounds publication rate", () => {
  const { chat, player, advance } = setup();
  const a = player("1", 0);
  assert.throws(() => chat.handle(0, join(room("qcA"), "forged"), a), /Invalid chat session/);
  chat.handle(0, join(room("qcA"), a.token), a);
  for (const text of ["", "\0", "x".repeat(256)])
    assert.throws(() => chat.handle(2, publish(room("qcA"), text), a));
  const bytes = publish(room("qcA"), "valid");
  for (let length = 0; length < bytes.length; length++)
    assert.throws(() => chat.handle(2, bytes.subarray(0, length), a));
  assert.throws(() => chat.handle(2, Buffer.concat([bytes, Buffer.of(0)]), a));
  chat.handle(2, bytes, a);
  assert.equal(chat.handle(2, bytes, a).event, "chat-rate-limited");
  advance(250);
  chat.handle(2, bytes, a);
  assert.equal(a.messages.length, 2);
  chat.handle(1, string(room("qcA")), a);
  assert.equal(chat.rooms.size, 0);
});
