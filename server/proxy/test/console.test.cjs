"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const net = require("node:net");
const { once } = require("node:events");
const { createConsole } = require("../src/console.cjs");
const { serverPlayTokenResponse } = require("../src/services/group.cjs");
const { Playlists } = require("../src/playlists.cjs");
const hostPlaylists = new Playlists(require("node:path").resolve(__dirname, "../../server.ini"));
const { Matchmaking } = require("../src/matchmaking.cjs");

test("direct debug matches use authenticated group handoffs and reject busy/foreign profiles", async () => {
  const { randomUUID } = require("node:crypto");
  const { MatchAllocations } = require("../src/match-allocation.cjs");
  const { debugMatch } = require("../src/debug-match.cjs");
  const state = { issuedTokens: new Map(), matches: new Map(), groupChannels: new Set(),
    matchmaking: new Matchmaking({ playlists: hostPlaylists, limit: 8, lobbyMs: 60000, playerWaitMs: 0 }) };
  state.allocations = new MatchAllocations({ ...state, key: Buffer.alloc(32, 0x17),
    gameServer: { address: "127.0.0.1", port: 20003, connectionType: 1 } });
  const profiles = [], pushed = [];
  for (let i = 0; i < 2; i++) {
    const claims = { sid: randomUUID(), gameSessionId: randomUUID(), profileId: randomUUID(), appBuildId: "main_1963", nameOnPlatform: `Debug${i}` };
    profiles.push(claims.profileId);
    const session = { claims, expires: Date.now() + 60000 };
    state.issuedTokens.set(`token${i}`, session);
    const request = Buffer.alloc(32, i + 1);
    state.groupChannels.add({ playTokenRequest: request, groupSession: session, groupToken: `token${i}`,
      push: response => pushed.push({ response, request, game: claims.gameSessionId }) });
  }
  await assert.rejects(debugMatch(state, "s02_65", "tdm", "arena", profiles), /No authenticated/);
  await assert.rejects(debugMatch(state, "main_1963", "occupy", "arena", profiles), /not been reconstructed/);
  assert.equal(state.matchmaking.lobbies.size, 0);
  const result = await debugMatch(state, "main_1963", "tdm", "arena", profiles);
  assert.equal(result.players.length, 2);
  assert.deepEqual(result.players.map(p => p.team), [0, 1]);
  assert.equal(pushed.length, 2);
  for (const { response, request, game } of pushed) {
    const match = state.matches.get(game);
    assert.deepEqual(response, serverPlayTokenResponse(request, request.subarray(0, 16), match.endpoint, match));
  }
  await assert.rejects(debugMatch(state, "main_1963", "tdm", "arena", profiles), /already assigned/);
});

test("host match commands prepare, edit and cancel a lobby through the loopback console", { timeout: 5000 }, async t => {
  const state = { matchmaking: new Matchmaking({ playlists: hostPlaylists, limit: 8, lobbyMs: 60000, playerWaitMs: 0 }) };
  const { socket } = await connect(t, state);
  async function ask(command) {
    socket.write(command + "\n");
    let answer = "";
    while (!answer.endsWith("\n")) answer += (await once(socket, "data"))[0];
    return answer;
  }
  const created = JSON.parse((await ask("match-create main_1963 tdm arena 4")).slice(3));
  assert.equal(created.capacity, 4);
  assert.equal(created.state, "waiting");
  assert.match(await ask(`match-plan ${created.id} tdm arena 3`), /^error Capacity/);
  const edited = JSON.parse((await ask(`match-plan ${created.id} occupy echelon-hq 6`)).slice(3));
  assert.equal(edited.mode, "occupy");
  const snapshot = JSON.parse((await ask("matches")).slice(3));
  assert.equal(snapshot.catalogs.length, 2);
  assert.equal(snapshot.lobbies[0].map, "echelon-hq");
  assert.equal(JSON.parse((await ask(`match-cancel ${created.id}`)).slice(3)).cancelled, true);
  assert.deepEqual(JSON.parse((await ask("matches")).slice(3)).lobbies, []);
});

test("a match starts through the console and admission returns only that player's frozen placement", { timeout: 5000 }, async t => {
  const { randomUUID } = require("node:crypto");
  const { MatchAllocations } = require("../src/match-allocation.cjs");
  const { CATALOGS, nativeGuid } = require("../src/match-catalog.cjs");
  const state = { issuedTokens: new Map(), matches: new Map(), groupChannels: new Set(),
    matchmaking: new Matchmaking({ playlists: hostPlaylists, limit: 8, lobbyMs: 60000, playerWaitMs: 0 }) };
  state.allocations = new MatchAllocations({ ...state, key: Buffer.alloc(32, 0x17),
    gameServer: { address: "192.0.2.17", port: 20003, connectionType: 1 } });
  const lobby = state.matchmaking.create("main_1963", "tdm", "arena", 2);
  const claims = { sid: randomUUID(), gameSessionId: randomUUID(), profileId: randomUUID(), appBuildId: "main_1963", nameOnPlatform: "Player" };
  const authentication = { claims, expires: Date.now() + 60000 };
  state.issuedTokens.set("test-authentication", authentication);
  const tdm = CATALOGS.find(c => c.build === "main_1963").modes.find(m => m.key === "tdm");
  state.matchmaking.join({ push() {} }, authentication, [{ id: nativeGuid(tdm.playlist) }], "test-authentication");
  const { socket, logs } = await connect(t, state);
  const ask = async command => {
    const answer = once(socket, "data"); socket.write(command + "\n"); return (await answer)[0];
  };
  await ask(`match-voting ${lobby.id}`); await ask(`match-winner ${lobby.id}`);
  assert.match(await ask(`match-start ${lobby.id}`), /^error Not enough players/);
  const started = JSON.parse((await ask(`match-start ${lobby.id} force`)).slice(3));
  assert.equal(started.players.length, 1);
  const admitted = JSON.parse((await ask(`admit test-authentication ${claims.profileId} main_1963`)).slice(3));
    assert.deepEqual(admitted.match, { id: started.id, map: "arena", mode: "tdm", capacity: 2,
      playlist: tdm.playlist, rosterSize: 1, rosterTeamSizes: [1, 0], team: 0, slot: 0 });
  const snapshot = JSON.parse((await ask("matches")).slice(3));
  assert.equal(snapshot.running[0].state, "loading");
  assert(!JSON.stringify(snapshot).includes("test-authentication"));
  assert(!JSON.stringify(snapshot).includes(claims.gameSessionId));
  assert.equal((await ask(`match-report ${claims.gameSessionId} ${started.id} playing`)).trim(), 'ok {"accepted":true}');
  const playing = JSON.parse((await ask("matches")).slice(3));
  assert.equal(playing.running[0].state, "playing");
  assert(!JSON.stringify(logs).includes("test-authentication"));
});

async function connect(t, state, gameServer) {
  const logs = [];
  const { server } = createConsole({ address: "127.0.0.1:1", state,
    settings: { gameServer }, log: (event, fields) => logs.push({ event, ...fields }) });
  let socket;
  t.after(() => {
    socket?.destroy();
    return new Promise(resolve => server.close(resolve));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  socket = net.connect(server.address().port, "127.0.0.1");
  await once(socket, "connect");
  socket.setEncoding("utf8");
  return { socket, logs };
}

test("game-server admission rejects foreign, expired and revoked proxy sessions", { timeout: 5000 }, async t => {
  let valid = true;
  const claims = { gameSessionId: "12345678-1234-5678-9012-345678901235", sid: "12345678-1234-5678-9012-345678901234", profileId: "player", appBuildId: "main_1963", nameOnPlatform: "Player" };
  const state = { issuedTokens: new Map([["authentication", { claims,
    get expires() { return valid ? Date.now() + 60000 : 0; } }]]) };
  const { socket, logs } = await connect(t, state);
  const ask = async line => {
    const reply = once(socket, "data");
    socket.write(line + "\n");
    return (await reply)[0];
  };
  assert.equal(await ask("admit authentication player main_1963"), `ok ${JSON.stringify({ sessionId: claims.sid, gameSessionId: claims.gameSessionId, name: "Player", match: null })}\n`);
  for (const command of ["admit unknown player main_1963", "admit authentication other main_1963", "admit authentication player s02_65"])
    assert.match(await ask(command), /^error Invalid game-server session/);
  valid = false;
  assert.match(await ask("admit authentication player main_1963"), /^error Invalid game-server session/);
  assert.deepEqual(logs, [], "authentication values must not enter the console log");
});

test("the loopback console accepts split commands, sends the menu token and answers errors", { timeout: 5000 }, async t => {
  const request = Buffer.alloc(32, 1), pushed = [];
  const endpoint = { address: "127.0.0.1", port: 20003, connectionType: 1 };
  const state = { matches: new Map([["game", { profile: "player" }]]), groupChannels: new Set([{
    channel: 6, playTokenRequest: request, groupSession: {
      expires: Date.now() + 60000, claims: { gameSessionId: "game" },
    }, push: response => pushed.push(response),
  }]) };
  const { socket, logs } = await connect(t, state, endpoint);
  let received = "";
  const replies = new Promise(resolve => socket.on("data", chunk => {
    received += chunk;
    if (received.split("\n").length === 6) resolve(received.trimEnd().split("\n"));
  }));
  socket.write("he");
  socket.write("lp\nmenu player\nmenu player\nmenu\nmenu player extra\n");
  const [help, success, missing, malformed, extra] = await replies;
  assert.ok(JSON.parse(help.slice(3)).some(line => line.startsWith("menu <profile>")));
  assert.equal(success, 'ok {"games":1,"channel":6}');
  assert.match(missing, /^error No Practice assignment/);
  for (const line of [malformed, extra]) assert.match(line, /^error unknown command/);
  assert.equal(state.matches.size, 0);
  assert.deepEqual(pushed, [serverPlayTokenResponse(request, request.subarray(0, 16), endpoint)]);
  assert.deepEqual(logs, [{ event: "console-menu", profile: "player", games: 1, channel: 6 }]);
});

test("the console rejects oversized complete and incomplete lines before executing them", { timeout: 5000 }, async t => {
  for (const ending of ["", "\n"]) {
    const { socket } = await connect(t, { matches: new Map(), groupChannels: new Set() });
    let received = "";
    socket.on("data", chunk => { received += chunk; });
    const closed = once(socket, "close");
    socket.write("help" + " ".repeat(1024) + ending);
    await closed;
    assert.equal(received, "");
  }
});

test("an HTTP request closes the console before its body runs", { timeout: 5000 }, async t => {
  const { socket } = await connect(t, { matches: new Map(), groupChannels: new Set() });
  let received = "";
  socket.on("data", chunk => { received += chunk; });
  const closed = once(socket, "close");
  socket.write("POST / HTTP/1.1\r\nHost: 127.0.0.1:20097\r\n\r\nhelp\n");
  await closed;
  assert.equal(received, "");
});

test("matchmaking-lock cancels waiting lobbies and blocks new searches until unlocked", { timeout: 5000 }, async t => {
  const { randomUUID } = require("node:crypto");
  const { CATALOGS, nativeGuid } = require("../src/match-catalog.cjs");
  const { packet, varint } = require("../src/wire.cjs");
  const state = { matchmaking: new Matchmaking({ playlists: hostPlaylists, limit: 8, lobbyMs: 60000, playerWaitMs: 0 }) };
  const tdm = CATALOGS.find(c => c.build === "main_1963").modes.find(m => m.key === "tdm");
  const auth = () => ({
    claims: { sid: randomUUID(), gameSessionId: randomUUID(), profileId: randomUUID(), appBuildId: "main_1963", nameOnPlatform: "Player" },
    expires: Date.now() + 60000,
  });
  const pushed = [];
  const ch1 = { push: pkt => pushed.push(pkt) };
  state.matchmaking.join(ch1, auth(), [{ id: nativeGuid(tdm.playlist) }], "tok-1");
  assert.equal(state.matchmaking.lobbies.size, 1);

  const { socket } = await connect(t, state);
  const ask = async cmd => {
    const answer = once(socket, "data");
    socket.write(cmd + "\n");
    return (await answer)[0];
  };
  assert.deepEqual(JSON.parse((await ask("matchmaking-lock")).slice(3)), { locked: false });
  assert.deepEqual(JSON.parse((await ask("matchmaking-lock true")).slice(3)), { locked: true, cancelled: 1 });
  assert.equal(state.matchmaking.lobbies.size, 0);
  assert.deepEqual(pushed, [packet(1, varint(11))]);

  const replyWhileLocked = state.matchmaking.join({ push() {} }, auth(), [{ id: nativeGuid(tdm.playlist) }], "tok-2");
  assert.deepEqual(replyWhileLocked, packet(1, varint(11)));
  assert.equal(state.matchmaking.lobbies.size, 0);

  assert.deepEqual(JSON.parse((await ask("matchmaking-lock false")).slice(3)), { locked: false, cancelled: 0 });
  const replyAfterUnlock = state.matchmaking.join({ push() {} }, auth(), [{ id: nativeGuid(tdm.playlist) }], "tok-3");
  assert.deepEqual(replyAfterUnlock, packet(2, varint(1)));
  assert.equal(state.matchmaking.lobbies.size, 1);
});

test("the console only accepts valid loopback addresses", () => {
  for (const address of ["127.0.0.1:20097", "::1:20097", "[::1]:20097"]) {
    const { host, port } = createConsole({ address });
    assert.ok(["127.0.0.1", "::1"].includes(host));
    assert.equal(port, 20097);
  }
  for (const address of ["0.0.0.0:20097", "192.0.2.1:20097", "localhost:20097", "127.0.0.1:0", "127.0.0.1:65536"])
    assert.throws(() => createConsole({ address }), /loopback host:port/);
});
