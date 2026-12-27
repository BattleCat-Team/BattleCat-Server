"use strict";
// The hub over its real TLS link, with a stand-in for the peer program and the backend console.
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const tls = require("node:tls");
const { randomUUID } = require("node:crypto");
const { Hub, PROTOCOL } = require("../src/p2p/hub.cjs");
const { createCommands } = require("../src/console.cjs");
const { Matchmaking } = require("../src/matchmaking.cjs");
const { MatchAllocations } = require("../src/match-allocation.cjs");
const { Playlists } = require("../src/playlists.cjs");
const { CATALOGS, nativeGuid } = require("../src/match-catalog.cjs");
const { issueTicket, ticketPlayer, verifyTicket } = require("../src/tickets.cjs");

const CERTS = process.env.XD_TEST_CERT_DIR ?? path.resolve(__dirname, "../../certs");
const skip = !fs.existsSync(path.join(CERTS, "probe-server.pem")) && "run the certificate provisioner first";
const BUILD = "main_1963", KEY = Buffer.alloc(32, 0x17);
const tdm = CATALOGS.find(c => c.build === BUILD).modes.find(m => m.key === "tdm");

class Client {
  constructor(port) {
    this.queue = [];
    this.waiting = [];
    this.ids = 0;
    this.socket = tls.connect({ port, host: "127.0.0.1", rejectUnauthorized: false });
    let buffer = "";
    this.socket.setEncoding("utf8").on("error", () => {}).on("data", chunk => {
      buffer += chunk;
      const lines = buffer.split("\n");
      buffer = lines.pop();
      for (const line of lines) {
        const message = JSON.parse(line), index = this.waiting.findIndex(({ wanted }) => wanted(message));
        if (index < 0) this.queue.push(message);
        else this.waiting.splice(index, 1)[0].resolve(message);
      }
    });
  }

  send(message) { this.socket.write(`${JSON.stringify(message)}\n`); }

  next(wanted) {
    if (typeof wanted === "string") { const type = wanted; wanted = message => message.t === type; }
    const index = this.queue.findIndex(wanted);
    if (index >= 0) return Promise.resolve(this.queue.splice(index, 1)[0]);
    return new Promise((resolve, reject) => {
      this.waiting.push({ wanted, resolve });
      setTimeout(() => reject(Error(`no ${wanted} message`)), 4000).unref();
    });
  }

  async ask(to, line) {
    const id = ++this.ids;
    this.send({ t: "ask", id, to, line });
    const answer = await this.next(message => message.t === "answer" && message.id === id);
    if (answer.error !== undefined) throw Error(answer.error);
    return answer.ok;
  }
}

async function service(t) {
  const players = new Map(), backend = [], logs = [];
  const state = { issuedTokens: new Map(), matches: new Map(), groupChannels: new Set() };
  state.playlists = new Playlists(path.resolve(__dirname, "../../server.ini"));
  state.matchmaking = new Matchmaking({ playlists: state.playlists, limit: 32, lobbyMs: 60000, playerWaitMs: 0, bots: true });
  const settings = { matchKey: KEY, listenAddress: "127.0.0.1", maxConnections: 32, p2p: { port: 0, relay: true, maxRelayed: 4, relayKbit: 1500,
    stunServers: ["stun.example.com:3478"], tlsCert: path.join(CERTS, "probe-server.pem"), tlsKey: path.join(CERTS, "probe-server-key.pem"),
    rules: { XD_GAMESERVER_TICK_RATE: "30" }, xpLimits: { minMatchSeconds: 0 } } };
  const hub = new Hub({ settings, state, log: (event, fields) => logs.push({ event, ...fields }),
    authority: { verifyAccess: token => players.get(token) ?? null, allowsBuild: build => build === BUILD },
    run: line => createCommands({ state, settings: { ...settings, gameServer: session => hub.menuServer(session) }, log() {} })(line),
    backend: async line => { backend.push(line); return {}; }, hosts: { probeMs: 300, settleMs: 20 } });
  state.hub = hub;
  state.allocations = new MatchAllocations({ ...state, key: KEY, hosts: hub.hosts, gameServer: session => hub.menuServer(session), winnerShownMs: 0 });
  const port = await hub.listen();
  const clients = [];
  t.after(async () => { for (const client of clients) client.socket.destroy(); await hub.close(); });

  const connect = () => { const client = new Client(port); clients.push(client); return client; };
  async function join(name, options = {}) {
    const claims = { sid: randomUUID(), gameSessionId: randomUUID(), profileId: randomUUID(), appBuildId: BUILD, nameOnPlatform: name };
    const login = `login-${name}`, session = { claims, expires: Date.now() + 60000 };
    players.set(`access-${name}`, { profile: claims.profileId, name });
    state.issuedTokens.set(login, session);
    const client = connect(), hello = { t: "hello", protocol: PROTOCOL, token: `access-${name}`, build: BUILD, gamePort: 20000 + clients.length,
      tunnelPort: 21000 + clients.length, allowHosting: true, maps: ["arena"], net: { nat: "cone", addresses: [`127.0.0.1:${30000 + clients.length}`], local: [] }, ...options };
    client.send(hello);
    const welcome = await client.next("welcome");
    const ticket = purpose => issueTicket(KEY, purpose, BUILD, login, ticketPlayer(claims));
    return { client, claims, login, session, hello, welcome, ticket, profile: claims.profileId,
      admit: purpose => client.ask("proxy", `admit ${login} ${ticket(purpose)} ${BUILD}`),
      queue: () => state.matchmaking.join({ push() {} }, session, [{ id: nativeGuid(tdm.playlist) }], login) };
  }
  return { hub, state, backend, logs, connect, join, players };
}

test("links need a valid session, build and protocol", { skip, timeout: 10000 }, async t => {
  const { connect, players } = await service(t);
  players.set("access", { profile: randomUUID(), name: "Anna" });
  const hello = { t: "hello", protocol: PROTOCOL, token: "access", build: BUILD, gamePort: 20001, tunnelPort: 20002 };
  for (const [change, reason] of [[{ token: "other" }, /Sign in again/], [{ build: "s02_65" }, /does not allow/], [{ protocol: 0 }, /Update your/],
    [{ gamePort: 0 }, /local ports/], [{ t: "ask" }, /hello first/]]) {
    const client = connect();
    client.send({ ...hello, ...change });
    assert.match((await client.next("refused")).reason, reason);
  }
});

test("a PC runs its own player's menu and nothing else", { skip, timeout: 10000 }, async t => {
  const { hub, state, backend, join } = await service(t);
  const anna = await join("Anna"), ben = await join("Ben");
  assert.deepEqual(anna.welcome.rules, { XD_GAMESERVER_TICK_RATE: "30" });
  assert.deepEqual(anna.welcome.stunServers, ["stun.example.com:3478"]);
  assert.deepEqual(hub.menuServer(anna.session), { address: "127.0.0.1", port: anna.hello.gamePort, connectionType: 1 });

  const menu = await anna.admit("menu");
  assert.equal(menu.name, "Anna");
  assert.equal(menu.purpose, "menu");
  assert.notEqual(menu.sessionId, anna.claims.sid, "real session IDs stay here");
  assert.ok(!JSON.stringify(menu).includes(anna.claims.gameSessionId));
  assert.ok(verifyTicket(KEY, menu.matchmakingToken, "mm", BUILD, anna.login));
  await anna.client.ask("backend", `session ${menu.sessionId} ${anna.profile} ${BUILD}`);
  await anna.client.ask("backend", `player ${anna.profile} ${BUILD}`);
  assert.deepEqual(backend, [`session ${anna.claims.sid} ${anna.profile} ${BUILD}`, `player ${anna.profile} ${BUILD}`]);

  // Another player's world, data and lobby, experience outside matches and anything unlisted are refused.
  backend.length = 0;
  for (const [to, line] of [["proxy", `admit ${ben.login} ${ben.ticket("menu")} ${BUILD}`], ["backend", `player ${ben.profile} ${BUILD}`],
    ["backend", `prestige-start ${ben.profile} ${BUILD}`], ["backend", `grant-xp ${anna.profile} 5000`], ["backend", `match-complete ${anna.profile} {}`],
    ["backend", `grant-item ${anna.profile} X`], ["backend", "accounts"], ["proxy", "matches"], ["proxy", `menu ${ben.profile}`], ["shell", "dir"],
    ["backend", `player ${anna.profile} ${BUILD}\ngrant-xp ${anna.profile} 5000`], ["backend", `session ${anna.claims.sid} ${anna.profile} ${BUILD}`],
    ["proxy", `admit ${anna.login} ${anna.ticket("menu").replace(/.$/u, "!")} ${BUILD}`], ["proxy", `admit ${anna.login} ${anna.ticket("mm")} ${BUILD}`]])
    await assert.rejects(anna.client.ask(to, line), undefined, line);
  assert.deepEqual(backend, []);

  // The menu follows its lobby.
  anna.client.send({ t: "watch", id: 7, handle: menu.gameSessionId });
  assert.equal((await anna.client.next("event")).value, null);
  anna.queue();
  const { value } = await anna.client.next("event");
  assert.equal(value.id, [...state.matchmaking.lobbies.keys()][0]);
});

test("a match runs on the chosen player's PC and ends when that game closes", { skip, timeout: 10000 }, async t => {
  const { hub, state, backend, join } = await service(t);
  const anna = await join("Anna"), ben = await join("Ben", { allowHosting: false });
  for (const player of [anna, ben]) { await player.admit("menu"); player.queue(); }
  const [lobby] = state.matchmaking.lobbies.values();
  lobby.map = "arena"; lobby.mode = "tdm";
  lobby.ballot.pin(lobby.ballot.pool.find(choice => choice.map === "arena" && choice.mode === "tdm"));
  const started = state.allocations.startHosted(lobby.id, true);
  const [hostSide, memberSide] = [await anna.client.next("open"), await ben.client.next("open")];
  assert.deepEqual([hostSide.role, memberSide.role], ["host", "member"]);
  assert.equal(hostSide.key, memberSide.key);
  assert.deepEqual(hostSide.remote, ben.hello.net.addresses);
  ben.client.send({ t: "path", path: memberSide.path, state: "direct", rtt: 12.5 });
  const match = await started;
  assert.equal(match.host, anna.profile);
  assert.equal((await ben.client.next("use")).match, match.id);
  assert.equal(state.matches.get(anna.claims.gameSessionId).endpoint.port, anna.hello.gamePort);
  assert.equal(state.matches.get(ben.claims.gameSessionId).endpoint.port, ben.hello.tunnelPort);

  const purpose = `match-${match.id}`;
  await assert.rejects(ben.admit(purpose), /not hosted here/);
  const line = `admit ${ben.login} ${ben.ticket(purpose)} ${BUILD}`;
  const admitted = await anna.client.ask("proxy", line);
  assert.equal(admitted.match.id, match.id);
  assert.equal(admitted.profile, ben.profile);
  await anna.client.ask("proxy", `match-report ${admitted.gameSessionId} ${match.id} playing`);

  // Each stay that ends early saves its statistics once.
  const leave = `match-left ${ben.profile} ${JSON.stringify({ kills: 2, playtimeSeconds: 10, statDeltas: { S: 2 } })}`;
  backend.length = 0;
  await anna.client.ask("backend", leave);
  await assert.rejects(anna.client.ask("backend", leave), /already recorded/);
  await anna.client.ask("proxy", line);
  await anna.client.ask("backend", leave);
  assert.deepEqual(backend, [leave, leave]);
  await assert.rejects(ben.client.ask("backend", leave), /not in a world/);

  backend.length = 0;
  await anna.client.ask("backend", `player ${ben.profile} ${BUILD}`);
  await assert.rejects(anna.client.ask("backend", `prestige-start ${ben.profile} ${BUILD}`));
  await anna.client.ask("backend", `match-complete ${ben.profile} ${JSON.stringify({ xpGained: 1e6, playtimeSeconds: 10, weaponXp: {}, note: "two words" })}`);
  await assert.rejects(anna.client.ask("backend", `match-complete ${ben.profile} {}`), /already recorded/);
  assert.equal(backend.length, 2);
  const recorded = JSON.parse(backend[1].slice(`match-complete ${ben.profile} `.length));
  assert.equal(recorded.xpGained, 1500);
  assert.equal(recorded.note, "two words");

  // Anna's player earned experience that was never recorded; her game closes.
  await anna.admit(purpose);
  anna.client.send({ t: "progress", match: match.id, players: { [anna.profile]: { xp: 200 }, [ben.profile]: { xp: 200 } } });
  anna.client.send({ t: "quit" });
  await new Promise(resolve => anna.client.socket.once("close", resolve));
  assert.equal(state.allocations.running.size, 0);
  assert.equal(state.matches.size, 0, "everyone can queue again");
  assert.equal(hub.peers.has(anna.profile), false);
  assert.deepEqual(backend.slice(2), [`grant-xp ${anna.profile} 200`], "a recorded result is not paid twice");
  assert.throws(() => hub.menuServer(anna.session), /not connected/);
});

test("a broken link resumes without losing the hosted match", { skip, timeout: 10000 }, async t => {
  const { hub, state, connect, join } = await service(t);
  const anna = await join("Anna");
  const menu = await anna.admit("menu");
  anna.queue();
  const [lobby] = state.matchmaking.lobbies.values();
  lobby.ballot.pin(lobby.ballot.pool.find(choice => choice.map === "arena"));
  Object.assign(lobby, { map: "arena" });
  const match = await state.allocations.startHosted(lobby.id, true);
  const peer = hub.peers.get(anna.profile);
  anna.client.socket.destroy();
  while (peer.connected) await new Promise(resolve => setTimeout(resolve, 5));
  hub.prune();
  state.allocations.tick();
  assert.equal(state.allocations.running.size, 1);

  const again = connect();
  again.send({ ...anna.hello, resume: anna.welcome.resume });
  assert.equal((await again.next("welcome")).resumed, true);
  assert.equal(hub.peers.get(anna.profile), peer);
  await again.ask("backend", `session ${menu.sessionId} ${anna.profile} ${BUILD}`);
  assert.ok(peer.hosting.has(match.id));

  // Starting the game again without the resume token is a new game: the old one's match is over.
  const restarted = connect();
  restarted.send(anna.hello);
  assert.equal((await restarted.next("welcome")).resumed, false);
  assert.equal(state.allocations.running.size, 0);
});
