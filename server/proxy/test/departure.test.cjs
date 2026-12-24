"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { Matchmaking } = require("../src/matchmaking.cjs");

const maker = () => new Matchmaking({ limit: 8, lobbyMs: 1000, departure: { settleMs: 3500, timeoutMs: 5000 } });

test("a match waits until the player's game has left the menu and settled", (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const matchmaking = maker(), told = [];
  let sent = 0;
  const leave = matchmaking.watch("game", (update) => told.push(update));
  assert.equal(matchmaking.inMenu("game"), true);
  matchmaking.afterDeparture("game", () => sent++);
  assert.deepEqual(told, [null, { depart: true }]);
  t.mock.timers.tick(1000);
  leave();
  assert.equal(matchmaking.inMenu("game"), false);
  t.mock.timers.tick(3499);
  assert.equal(sent, 0, "the client still loads the frontend");
  t.mock.timers.tick(1);
  assert.equal(sent, 1);
  t.mock.timers.tick(60000);
  assert.equal(sent, 1, "the timeout no longer applies");
});

test("a match is sent at once without a menu, and after a while to a game that does not leave", (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const matchmaking = maker();
  let sent = 0;
  matchmaking.afterDeparture("elsewhere", () => sent++);
  assert.equal(sent, 1);
  const leave = matchmaking.watch("stuck", () => {});
  matchmaking.afterDeparture("stuck", () => sent++);
  t.mock.timers.tick(5000);
  assert.equal(sent, 2);
  leave();
  t.mock.timers.tick(60000);
  assert.equal(sent, 2, "a late departure does not send the match twice");
});
