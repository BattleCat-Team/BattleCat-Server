"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { Matchmaking } = require("../src/matchmaking.cjs");
const { MatchAllocations } = require("../src/match-allocation.cjs");
const { Playlists } = require("../src/playlists.cjs");
const { CATALOGS, nativeGuid } = require("../src/match-catalog.cjs");
const { parseMatchRequest } = require("../src/services/match.cjs");
const playlists = new Playlists(path.resolve(__dirname, "../../server.ini"));

// The three flags of a search: only the same input, a gamepad, a party without a common input.
const MOUSE = [0, 0, 0], GAMEPAD = [0, 1, 0], ONLY_MOUSE = [1, 0, 0], ONLY_GAMEPAD = [1, 1, 0], MIXED = [0, 0, 1];

function setup(inputMatchmaking = true) {
  const matches = new Map(), issuedTokens = new Map();
  const maker = new Matchmaking({ playlists, limit: 64, lobbyMs: 60000, playerWaitMs: 0, bots: true, inputMatchmaking, choose: () => 0 });
  const allocator = new MatchAllocations({ matchmaking: maker, matches, issuedTokens, key: Buffer.alloc(32, 0x23), groupChannels: new Set(),
    gameServer: { address: "192.0.2.17", port: 20003, connectionType: 1 } });
  const search = [{ id: nativeGuid(CATALOGS.find(c => c.build === "main_1963").modes[0].playlist) }];
  let count = 0;
  /// Searches with these flags; returns the player's lobby, or their match if they joined a running one.
  function join(flags) {
    const id = `player-${++count}`, profileId = `0000000${count}-1234-5678-9012-345678901234`.slice(-36);
    const session = { claims: { appBuildId: "main_1963", gameSessionId: id, profileId, userId: profileId, nameOnPlatform: id },
      expires: Date.now() + 60000 };
    issuedTokens.set(id, session);
    maker.join({ push() {} }, session, search, id, flags);
    return maker.members.get(id)?.lobby ?? matches.get(id).match.id;
  }
  return { maker, allocator, join };
}

test("players who want the same input only share a lobby with it", () => {
  const { maker, join } = setup();
  const gamepads = join(ONLY_GAMEPAD);
  const others = join(MOUSE);
  assert.notEqual(others, gamepads);
  assert.equal(join(GAMEPAD), gamepads, "a gamepad player who takes anyone fits both");
  assert.equal(join(ONLY_GAMEPAD), gamepads);
  assert.equal(join(MIXED), others, "a party without a common input does not count as either");
  const mice = join(ONLY_MOUSE);
  assert(![gamepads, others].includes(mice), "the other lobby has a mixed party");
  assert.equal(join(ONLY_MOUSE), mice);
  assert.equal(maker.lobbies.size, 3);
});

test("without a same input player everyone plays together", () => {
  const { maker, join } = setup();
  for (const flags of [MOUSE, GAMEPAD, MIXED, undefined]) join(flags);
  assert.equal(maker.lobbies.size, 1);
});

test("the server's setting decides whether the choice counts", () => {
  const { maker, join } = setup(false);
  for (const flags of [ONLY_GAMEPAD, ONLY_MOUSE, MIXED]) join(flags);
  assert.equal(maker.lobbies.size, 1);
});

test("a running match takes late joiners by the same rule", () => {
  const { maker, allocator, join } = setup();
  const lobby = join(ONLY_GAMEPAD);
  maker.finishVoting(lobby);
  const match = allocator.start(lobby).id;
  assert.notEqual(join(MOUSE), match);
  assert.equal(join(GAMEPAD), match);
  assert.equal(join(ONLY_GAMEPAD), match);
});

test("the flags come out of a native request", () => {
  for (const build of ["season2", "season3"]) {
    const request = Buffer.from(fs.readFileSync(path.join(__dirname, `fixtures/${build}-practice-request.hex`), "utf8").trim(), "hex");
    const { input } = parseMatchRequest(request, CATALOGS.find(c => c.name === build).build);
    assert.deepEqual(input, [0, 0, 0]);
  }
});
