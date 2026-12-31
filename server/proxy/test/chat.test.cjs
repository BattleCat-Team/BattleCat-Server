"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join: pathJoin } = require("node:path");
const { Chat } = require("../src/services/chat.cjs");
const { createBotCommands, parseBotCommand } = require("../src/services/bot-commands.cjs");
const { string, varint, lease } = require("../src/wire.cjs");

const match = "00000000-0000-4000-8000-000000000001";
const otherMatch = "00000000-0000-4000-8000-000000000002";
const room = type => `system_${type}_${match}`;
const join = (name, token) => Buffer.concat([string(name), lease(token, 3600), varint(0)]);
const publish = (name, text, extra = "") => Buffer.concat([string(name), string(text), string(text), string(extra), varint(0)]);

function setup() {
  let now = 1000;
  const issuedTokens = new Map(), matches = new Map(), chatLogs = [];
  const chat = new Chat({ issuedTokens, matches, clock: () => now, logChat: entry => chatLogs.push(entry) });
  function player(id, team, matchId = match) {
    const token = "login-" + id;
    const claims = { userId: `00000000-0000-4000-8000-${id.padStart(12, "0")}`,
      profileId: `00000000-0000-4000-9000-${id.padStart(12, "0")}`, gameSessionId: id, nameOnPlatform: "Player " + id };
    const session = { claims, expires: 100000 };
    issuedTokens.set(token, session);
    matches.set(id, { expires: 100000, profile: claims.profileId, match: { id: matchId, team } });
    return { token, session, messages: [], push(message) { this.messages.push(message); } };
  }
  return { chat, player, issuedTokens, matches, chatLogs, advance(ms) { now += ms; } };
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
  assert.deepEqual(chatLogs, [{ room: room("qcA"), profile: a.session.claims.profileId, player: "hello team", recipients: 2, text: "hello team" }]);
  advance(250);
  chat.handle(2, publish(room("qcA"), "again"), a);
  assert.equal(chatLogs.length, 2);
  assert.equal(chatLogs[1].text, "again");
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

test("bot commands go to the game server and their result to the whole match", async () => {
  const { chat, player } = setup();
  const lines = [];
  const caller = player("1", 0), enemy = player("2", 1), foreign = player("3", 0, otherMatch);
  chat.handle(0, join(room("pvpAll"), caller.token), caller);
  chat.handle(0, join(room("pvpA"), caller.token), caller);
  chat.handle(0, join(room("pvpAll"), enemy.token), enemy);
  chat.handle(0, join(`system_pvpAll_${otherMatch}`, foreign.token), foreign);
  // Off: ordinary text.
  assert.equal(chat.handle(2, publish(room("pvpAll"), "!bots +1"), caller).event, "chat-published");
  for (const peer of [caller, enemy]) peer.messages.length = 0;

  chat.changeBots = createBotCommands(async line => {
    lines.push(line);
    if (line === "sessions") return [{ id: 4, world: "menu", player: { profile: caller.session.claims.profileId } },
      { id: 7, world: "match", player: { profile: caller.session.claims.profileId } }];
    return { changed: 1, bots: 12, players: 2, alpha: 7, bravo: 7, teamLimit: 64 };
  });
  chat.handle(1, string(room("pvpA")), caller);
  chat.handle(0, join(room("pvpA"), caller.token), caller);
  caller.chatNextMessage = 0;
  assert.equal(chat.handle(2, publish(room("pvpA"), "!bots +1"), caller).event, "chat-bot-command");
  await new Promise(setImmediate);
  assert.deepEqual(lines, ["sessions", "addbots 7 1"]);
  assert.equal(caller.messages.length, 1);
  assert.deepEqual(enemy.messages, caller.messages);
  assert.equal(foreign.messages.length, 0);
  assert.ok(caller.messages[0].includes("1 bot added. 12 bots and 2 players (7 vs 7, 14/128)."));

  chat.changeBots = createBotCommands(async () => { throw Error("bots cannot join"); });
  caller.chatNextMessage = 0;
  chat.handle(2, publish(room("pvpAll"), "!bots -20"), caller);
  await new Promise(setImmediate);
  assert.ok(caller.messages[1].includes("The bots did not change: bots cannot join"));
});

test("only a signed number after !bots is a command", () => {
  assert.equal(parseBotCommand("!bots +1"), 1);
  assert.equal(parseBotCommand(" !bots -12 "), -12);
  for (const text of ["!bots", "!bots 1", "!bots +0", "!bots +1000", "say !bots +1", "!bots +1 7"]) assert.equal(parseBotCommand(text), null);
});
