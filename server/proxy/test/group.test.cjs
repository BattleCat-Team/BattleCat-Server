const test = require("node:test");
const assert = require("node:assert/strict");
const {
  handleGroup,
  returnToMenu,
  recoverMenu,
  scheduleGroupRequest,
  serverPlayTokenResponse,
  gameServerEndpoint,
} = require("../src/services/group.cjs");
const { string, varint, Reader, nativeUuid: guid } = require("../src/wire.cjs");
const { authResponse } = require("../src/services/auth.cjs");
function hello(token = "local-test", option = 0) {
  return Buffer.concat([
    string(token),
    varint(3600),
    varint(0),
    varint(0),
    varint(option),
  ]);
}
test("verified group hello yields an exact result-only frame", () => {
  const channel = {},
    session = { expires: Date.now() + 60000, claims: {} };
  const result = handleGroup(
    0,
    hello(),
    channel,
    new Map([["local-test", session]]),
  );
  const r = new Reader(result.response);
  assert.equal(r.number(), 4);
  assert.equal(r.number(), 1);
  assert.equal(r.number(), 0);
  r.done();
  assert.equal(channel.groupSession, session);
  assert.equal(handleGroup(7, Buffer.alloc(0), channel, new Map()).event, "group-operation-pending");
});
test("validated server-token request yields an opcode 44 frame with the requested IDs", () => {
  const channel = { channel: 1 },
    session = { expires: Date.now() + 60000, claims: {} };
  handleGroup(0, hello(), channel, new Map([["local-test", session]]));
  const request = Buffer.concat([
    Buffer.alloc(16),
    Buffer.from("c0d3c0d3c0d3c0d3c0d3c0d3c0d3c0d3", "hex"),
  ]);
  const result = handleGroup(42, request, channel, new Map(), {
    serverPlayToken: true,
  });
  assert.equal(result.event, "group-server-play-token-replied");
  const r = new Reader(result.response);
  const declared = r.number();
  assert.equal(declared & 1, 0);
  assert.equal(declared / 2, result.response.length - r.offset);
  assert.equal(r.number(), 44);
  assert.deepEqual(r.bytes(16), Buffer.alloc(16));
  assert.ok(r.bytes(result.response.length - r.offset).length > 0);
  r.done();
  assert.throws(
    () => serverPlayTokenResponse(Buffer.alloc(31)),
    /Invalid server-token request/,
  );
});
test("an assignment reaches two group channels without replaying to a watcher", () => {
  const session = { expires: Date.now() + 60000, claims: {} },
    assignments = new Map();
  const request = Buffer.concat([
    Buffer.alloc(16),
    Buffer.from("c0d3c0d3c0d3c0d3c0d3c0d3c0d3c0d3", "hex"),
  ]);
  // Open a third channel after assignment to verify the push is not replayed.
  const ask = (id) => {
    const channel = { channel: id };
    handleGroup(0, hello(), channel, new Map([["local-test", session]]));
    return handleGroup(42, request, channel, new Map(), {
      serverPlayToken: true,
      assignments,
    });
  };
  const first = ask(4);
  assert.equal(ask(4).response, undefined);
  const second = ask(5), later = ask(6);
  assert.ok(first.response);
  assert.ok(second.response);
  assert.equal(later.event, "group-server-play-token-already-assigned");
  assert.equal(later.response, undefined);
  assert.equal(ask(5).response, undefined);
  // After the hourly re-login one channel asked alone; the next one completes the pair.
  const relogin = new Map();
  const askAgain = (id) => {
    const channel = { channel: id };
    handleGroup(0, hello(), channel, new Map([["local-test", session]]));
    return handleGroup(42, request, channel, new Map(), { assignments: relogin });
  };
  assert.ok(askAgain(2).response);
  assert.ok(askAgain(3).response);
  assert.equal(askAgain(4).response, undefined);
  const fresh = { channel: 1 };
  handleGroup(0, hello(), fresh, new Map([["local-test", session]]));
  assert.ok(
    handleGroup(42, request, fresh, new Map(), {
      serverPlayToken: true,
      assignments: new Map(),
    }).response,
  );
});
test("reconnecting with three concurrent group requests still receives only two assignments", () => {
  const assignments = new Map(),
    pending = [],
    results = [];
  const tokens = new Map([
    ["local-test", { expires: Date.now() + 60000, claims: {} }],
  ]);
  let active = true;
  const queue = (id) => {
    const channel = { channel: id };
    handleGroup(0, hello(), channel, tokens);
    scheduleGroupRequest(
      42,
      Buffer.alloc(32),
      channel,
      tokens,
      () => ({ assignments }),
      {
        delayMs: 250,
        isActive: () => active,
        schedule: (callback) => pending.push(callback),
        onResult: (result) => results.push(result),
        onError: (error) => {
          throw error;
        },
      },
    );
  };
  queue(3);
  queue(4);
  queue(5);
  assert.equal(results.length, 0);
  pending.splice(0).forEach((callback) => callback());
  assert.deepEqual(results.map(result => Boolean(result.response)), [true, true, false]);
  queue(6);
  pending.splice(0).forEach((callback) => callback());
  assert.equal(
    results.at(-1).event,
    "group-server-play-token-already-assigned",
  );
  queue(3);
  active = false;
  pending.splice(0).forEach((callback) => callback());
  assert.equal(results.length, 4);
});

test("a player whose proxy connection broke keeps playing and gets a token only if they lose the match", () => {
  const session = { expires: Date.now() + 60000, claims: { gameSessionId: "game" } };
  const tokens = new Map([["local-test", session]]);
  const match = { ticket: "ticket", expires: Date.now() + 60000, loaded: true, match: { id: "one" },
    endpoint: { address: "127.0.0.1", port: 20003, connectionType: 1 } };
  const reconnect = (matches, assignments = new Map()) => {
    const pending = [], results = [], channel = { channel: 2 };
    handleGroup(0, hello(), channel, tokens);
    scheduleGroupRequest(42, Buffer.alloc(32), channel, tokens, () => ({ assignments, matches }), {
      delayMs: 250, schedule: (callback) => pending.push(callback), onResult: (result) => results.push(result),
      onError: (error) => { throw error; },
    });
    return { results, tick: () => { pending.splice(0).forEach((callback) => callback()); return pending.length; } };
  };
  const playing = () => {
    const matches = new Map([["game", match]]), game = reconnect(matches);
    game.tick();
    assert.equal(game.tick(), 1, "the request waits while the match runs");
    assert.deepEqual(game.results.map(result => [result.event, result.response]), [["group-play-token-held", undefined]]);
    return { matches, ...game };
  };
  const lost = playing();
  lost.matches.delete("game");
  assert.equal(lost.tick(), 0);
  assert.equal(lost.results.length, 2);
  assert.ok(lost.results[1].response);
  const returned = playing();
  returned.matches.delete("game");
  session.menuReturnUntil = Date.now() + 90000;
  assert.equal(returned.tick(), 0);
  assert.equal(returned.results.length, 1, "the way back to the menu has its own token");
  const moved = playing();
  moved.matches.set("game", { ...match, ticket: "next" });
  assert.equal(moved.tick(), 0);
  assert.equal(moved.results.length, 1, "so has the next match");
  // A connection that brought the player into the match may ask again, as with another party ID.
  const same = reconnect(new Map([["game", match]]), new Map([["earlier", { delivered: new Set([1]), ticket: "ticket" }]]));
  same.tick();
  assert.ok(same.results[0].response);
  // A match that is still loading needs its token.
  const loading = reconnect(new Map([["game", { ...match, loaded: false }]]));
  loading.tick();
  assert.ok(loading.results[0].response);
});
test("server-token push preserves the party ID requested by the client", () => {
  const channel = { channel: 1 },
    session = { expires: Date.now() + 60000, claims: {} };
  handleGroup(0, hello(), channel, new Map([["local-test", session]]));
  const party = Buffer.from("1234567890abcdef1234567890abcdef", "hex");
  const request = Buffer.concat([party, Buffer.alloc(16)]);
  const configuredDifferentParty = Buffer.alloc(16, 0x11);
  const result = handleGroup(42, request, channel, new Map(), {
    serverPlayToken: true,
    partyGuid: configuredDifferentParty,
  });
  const r = new Reader(result.response);
  r.number();
  r.number();
  assert.deepEqual(r.bytes(16), party);
});
test("an auth-issued token remains valid when group opens on a later proxy connection", () => {
  const tokens = new Map();
  authResponse(
    {
      claims: {
        exp: Math.floor(Date.now() / 1000) + 3600,
        userId: "00000000-0000-4000-8000-000000000029",
        profileId: "12345678-1234-5678-9012-345678901234",
        sessionId: "00000000-0000-4000-8000-000000000001",
        nameOnPlatform: "Local test",
      },
      permissions: Buffer.alloc(9),
      locales: [],
    },
    tokens,
    Buffer.alloc(32),
  );
  const token = tokens.keys().next().value;
  const laterConnection = {};
  const result = handleGroup(0, hello(token), laterConnection, tokens);
  assert.equal(result.event, "group-hello-replied");
  assert.ok(laterConnection.groupSession);
});
test("server-token GameInfo retains the native parser field order", () => {
  const profile = Buffer.from("c0d3c0d3c0d3c0d3c0d3c0d3c0d3c0d3", "hex");
  const frame = serverPlayTokenResponse(
    Buffer.concat([Buffer.alloc(16), profile]),
  );
  const r = new Reader(frame);
  r.number();
  assert.equal(r.number(), 44);
  r.bytes(16);
  for (let i = 0; i < 2; i++) {
    r.string(1024);
    r.number();
    r.number();
    r.number();
  }
  const endpointBytes = r.number();
  assert.ok(endpointBytes > 0);
  r.bytes(endpointBytes);
  // Endpoint uses address bytes, uint16 port and zigzag int32 connection type.
  assert.equal(r.string(64), "127.0.0.1");
  assert.equal(r.number(), 20003);
  assert.equal(r.number(), 2);
  assert.deepEqual(r.bytes(16), profile);
  assert.deepEqual(r.bytes(16), Buffer.alloc(16));
  r.number();
  r.number();
  assert.equal(r.number(), 0);
  assert.equal(r.number(), 0);
  assert.equal(r.number(), 0);
  assert.equal(r.number(), 0);
  r.bytes(8);
  r.bytes(8);
  r.number();
  r.number();
  r.bytes(4);
  r.number();
  r.number();
  r.number();
  r.number();
  r.number();
  r.number();
  r.number();
  for (let i = 0; i < 9; i++) r.number();
  r.done();
});
test("game-server endpoint encodes address, port and zigzag connection type", () => {
  const r = new Reader(
    gameServerEndpoint({ address: "10.0.0.5", port: 7777, connectionType: 2 }),
  );
  assert.equal(r.string(64), "10.0.0.5");
  assert.equal(r.number(), 7777);
  assert.equal(r.number(), 4);
  r.done();
  assert.equal(
    new Reader(
      gameServerEndpoint({ address: "a", port: 1, connectionType: -1 }),
    )
      .bytes(4)
      .at(-1),
    1,
  );
  assert.throws(
    () =>
      gameServerEndpoint({
        address: "x".repeat(64),
        port: 1,
        connectionType: 1,
      }),
    /address/,
  );
  assert.throws(
    () => gameServerEndpoint({ address: "a\0b", port: 1, connectionType: 1 }),
    /address/,
  );
  assert.throws(
    () => gameServerEndpoint({ address: "a", port: 65536, connectionType: 1 }),
    /port/,
  );
  assert.throws(
    () =>
      gameServerEndpoint({ address: "a", port: 1, connectionType: 2 ** 31 }),
    /int32/,
  );
});
test("configured local party GUID is serialized as a native UUID struct", () => {
  const party = guid("12345678-9abc-def0-1234-56789abcdef0");
  assert.equal(party.toString("hex"), "78563412bc9af0de123456789abcdef0");
  const response = serverPlayTokenResponse(Buffer.alloc(32), party);
  const r = new Reader(response);
  r.number();
  r.number();
  assert.deepEqual(r.bytes(16), party);
  assert.throws(() => guid("not-a-guid"), /Invalid UUID/);
});
test("returning to the menu pushes to the latest active game channel and completes a fresh token pair", () => {
  for (const port of [20002, 20003]) {
    const profile = "local-player", game = "local-game", assignments = new Map();
    const session = { expires: Date.now() + 60000, claims: { profileId: profile, gameSessionId: game } };
    const tokens = new Map([["local-test", session]]), channels = new Set();
    const matches = new Map([[game, { profile, ticket: "practice-ticket", instance: "practice_zone" }],
      ["other-game", { profile: "another-player" }]]);
    const endpoint = { address: "127.0.0.1", port, connectionType: 1 };
    const options = { matches, assignments, gameServer: () => endpoint };
    const request = Buffer.concat([Buffer.alloc(16, 1), Buffer.alloc(16, 2)]);
    const pushed = [];
    const open = (id, authentication = session) => {
      const channel = { channel: id, push: (response) => pushed.push({ id, response }) };
      handleGroup(0, hello(), channel, new Map([["local-test", authentication]]));
      channels.add(channel);
      return channel;
    };
    const ask = (channel) => handleGroup(42, request, channel, tokens, options);
    assert.ok(ask(open(4)).response);
    assert.ok(ask(open(5)).response);
    assert.equal(ask(open(6)).response, undefined);
    const expired = open(7);
    expired.playTokenRequest = request;
    expired.groupSession = { ...session, expires: 0 };
    const unrelated = open(8, { ...session, claims: { gameSessionId: "other-game" } });
    unrelated.playTokenRequest = request;

    assert.deepEqual(returnToMenu(profile, { matches, groupChannels: channels, gameServer: options.gameServer }), { games: 1, channel: 6 });
    assert.equal(matches.has(game), false);
    assert.equal(matches.has("other-game"), true);
    const expected = serverPlayTokenResponse(request, request.subarray(0, 16), endpoint);
    assert.deepEqual(pushed, [{ id: 6, response: expected }]);
    matches.set(game, { profile, ticket: "practice-ticket", instance: "practice_zone" });
    test.mock.timers.enable({ apis: ["setTimeout"] });
    returnToMenu(profile, { matches, groupChannels: channels, gameServer: options.gameServer, delayMs: 3500 });
    assert.equal(matches.has(game), false, "the assignment ends at once");
    test.mock.timers.tick(3499);
    assert.equal(pushed.length, 1, "a game that already left loads its frontend first");
    test.mock.timers.tick(1);
    assert.deepEqual(pushed, [{ id: 6, response: expected }, { id: 6, response: expected }]);
    test.mock.timers.reset();
    assert.deepEqual(ask(open(9)).response, expected);
    assert.deepEqual(ask(open(10)).response, expected);
    assert.equal(ask(open(11)).response, undefined);
    // A match joined late is pushed, so nothing is asked for between two returns to the menu.
    for (const channel of [12, 13, 14]) {
      matches.set(game, { profile, ticket: "practice-ticket", instance: "practice_zone" });
      returnToMenu(profile, { matches, groupChannels: channels, gameServer: options.gameServer });
      assert.deepEqual(ask(open(channel)).response, expected, "every return to the menu gets an answer");
    }
  }
});

test("a menu command without a receiving channel or build endpoint preserves Practice", () => {
  const match = { profile: "local-player" }, matches = new Map([["local-game", match]]);
  assert.throws(() => returnToMenu("unknown", { matches, groupChannels: new Set() }), /No Practice assignment/);
  assert.throws(() => returnToMenu("local-player", { matches, groupChannels: new Set() }), /no group channel/);
  const channel = { playTokenRequest: Buffer.alloc(32), groupSession: {
    expires: Date.now() + 60000, claims: { gameSessionId: "local-game" },
  } };
  assert.throws(() => returnToMenu("local-player", { matches, groupChannels: new Set([channel]),
    gameServer: () => { throw Error("No game server for client build"); } }), /No game server/);
  assert.equal(matches.get("local-game"), match);
});

test("recoverMenu re-issues a delayed menu token only when no active match assignment exists", (t) => {
  const profile = "recover-player";
  const request = Buffer.alloc(32, 0x22);
  const endpoint = { address: "127.0.0.1", port: 20003, connectionType: 1 };
  const pushed = [];
  const channel = {
    channel: 9,
    playTokenRequest: request,
    groupToken: "tok",
    groupSession: { expires: Date.now() + 60000, claims: { profileId: profile, gameSessionId: "g1", appBuildId: "main_1963" } },
    push: (response) => pushed.push(response),
  };
  const matches = new Map([["g1", { profile, expires: Date.now() + 60000 }]]);
  assert.throws(() => recoverMenu(profile, { matches, groupChannels: new Set([channel]), gameServer: endpoint }), /active match/);
  matches.clear();
  t.mock.timers.enable({ apis: ["setTimeout"] });
  assert.deepEqual(recoverMenu(profile, { matches, groupChannels: new Set([channel]), gameServer: endpoint, delayMs: 7000 }), { channel: 9 });
  t.mock.timers.tick(6999);
  assert.equal(pushed.length, 0);
  t.mock.timers.tick(1);
  assert.deepEqual(pushed, [serverPlayTokenResponse(request, request.subarray(0, 16), endpoint)]);
  t.mock.timers.reset();
});

test("delayed menu return skips pushing a duplicate token if a reopened group channel already delivered one", (t) => {
  const profile = "dedup-player", game = "dedup-game";
  const request = Buffer.alloc(32, 0x33);
  const endpoint = { address: "127.0.0.1", port: 20003, connectionType: 1 };
  const session = { expires: Date.now() + 60000, claims: { profileId: profile, gameSessionId: game, appBuildId: "main_1963" } };
  const tokens = new Map([["tok", session]]);
  const pushed = [];
  const oldChannel = { channel: 6, playTokenRequest: request, groupToken: "tok", groupSession: session, push: (r) => pushed.push(r) };
  const newChannel = { channel: 10, groupToken: "tok", groupSession: session };
  const matches = new Map([[game, { profile, ticket: "match-ticket", instance: "match_1" }]]);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  returnToMenu(profile, { matches, groupChannels: new Set([oldChannel]), gameServer: endpoint, delayMs: 7000 });
  assert.ok(session.menuReturnUntil > Date.now(), "menuReturnUntil is armed immediately for reopened channels");
  assert.ok(handleGroup(42, request, newChannel, tokens, { gameServer: endpoint, matches }).response);
  t.mock.timers.tick(7000);
  assert.equal(pushed.length, 0, "the delayed push is suppressed once the reopened channel answered");
  t.mock.timers.reset();
});

test("reject unknown and expired session tokens", () => {
  assert.throws(
    () => handleGroup(0, hello(), {}, new Map()),
    /Invalid group session/,
  );
  assert.throws(
    () =>
      handleGroup(0, hello(), {}, new Map([["local-test", { expires: 0 }]])),
    /Invalid group session/,
  );
});
test("reject malformed hello and unauthenticated operations", () => {
  assert.throws(
    () => handleGroup(0, hello().subarray(0, -1), {}, new Map()),
    /Truncated/,
  );
  assert.throws(
    () =>
      handleGroup(0, Buffer.concat([hello(), Buffer.from([0])]), {}, new Map()),
    /Trailing/,
  );
  assert.throws(
    () => handleGroup(0, hello("local-test", 2), {}, new Map()),
    /bounds/,
  );
  assert.throws(
    () => handleGroup(42, Buffer.alloc(32), {}, new Map()),
    /unauthenticated/,
  );
});
test("a leader's party messages are answered with the party GUID", () => {
  const channel = {}, session = { expires: Date.now() + 60000, claims: {} };
  handleGroup(0, hello(), channel, new Map([["local-test", session]]));
  const party = guid("11111111-2222-3333-4444-555555555555");
  for (const [opcode, reply] of [[51, 52], [2, 3]]) {
    const r = new Reader(handleGroup(opcode, party, channel, new Map()).response);
    r.number();
    assert.equal(r.number(), reply);
    assert.deepEqual(r.bytes(16), party);
  }
});

test("returnToMenu retains the client's registered party GUID even after teammates leave the party", () => {
  const profile = "b0eda3ff-714b-4f86-b0a4-b4769251b364";
  const game = "game-session-party-dissolve";
  const endpoint = { address: "127.0.0.1", port: 20003, connectionType: 1 };
  const session = { expires: Date.now() + 60000, claims: { profileId: profile, gameSessionId: game, appBuildId: "main_1963" } };
  const tokens = new Map([["tok", session]]);
  const pushed = [];
  const channel = { channel: 6, push: (r) => pushed.push(r) };

  // Boot solo: initial playTokenRequest has ZERO_GUID as party.
  handleGroup(0, hello("tok"), channel, tokens);
  const bootRequest = Buffer.concat([Buffer.alloc(16), guid(profile)]);
  handleGroup(42, bootRequest, channel, tokens, { gameServer: endpoint });

  // Later in the session the player forms a party (registers party GUID via opcode 51/2).
  const partyGuid = guid("11111111-2222-3333-4444-555555555555");
  handleGroup(51, partyGuid, channel, tokens);

  // Teammate leaves mid-match, so playerParty now reports only 1 member.
  const matches = new Map([[game, { profile, ticket: "match-ticket", instance: "match_1" }]]);
  returnToMenu(profile, {
    matches,
    groupChannels: new Set([channel]),
    gameServer: endpoint,
    playerParty: () => ({ id: "11111111-2222-3333-4444-555555555555", members: [profile] }),
  });
  assert.equal(pushed.length, 1);
  const r = new Reader(pushed[0]);
  r.number();
  assert.equal(r.number(), 44);
  assert.deepEqual(r.bytes(16), partyGuid, "pushed menu token must carry the registered party GUID, not stale ZERO_GUID");
});
