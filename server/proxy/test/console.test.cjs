"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const net = require("node:net");
const { once } = require("node:events");
const { createConsole } = require("../src/console.cjs");
const { serverPlayTokenResponse } = require("../src/services/group.cjs");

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
  const claims = { sid: "12345678-1234-5678-9012-345678901234", profileId: "player", appBuildId: "main_1963", nameOnPlatform: "Player" };
  const state = { issuedTokens: new Map([["authentication", { claims,
    get expires() { return valid ? Date.now() + 60000 : 0; } }]]) };
  const { socket, logs } = await connect(t, state);
  const ask = async line => {
    const reply = once(socket, "data");
    socket.write(line + "\n");
    return (await reply)[0];
  };
  assert.equal(await ask("admit authentication player main_1963"), `ok ${JSON.stringify({ sessionId: claims.sid, name: "Player" })}\n`);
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

test("the console only accepts valid loopback addresses", () => {
  for (const address of ["127.0.0.1:20097", "::1:20097", "[::1]:20097"]) {
    const { host, port } = createConsole({ address });
    assert.ok(["127.0.0.1", "::1"].includes(host));
    assert.equal(port, 20097);
  }
  for (const address of ["0.0.0.0:20097", "192.0.2.1:20097", "localhost:20097", "127.0.0.1:0", "127.0.0.1:65536"])
    assert.throws(() => createConsole({ address }), /loopback host:port/);
});
