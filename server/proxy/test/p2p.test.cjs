"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { createHmac, randomBytes } = require("node:crypto");
const dgram = require("node:dgram");
const { once } = require("node:events");
const { bindFrame, readBind, stunAnswer, DATA } = require("../src/p2p/frames.cjs");
const { Datagrams } = require("../src/p2p/datagrams.cjs");
const { Paths, candidates } = require("../src/p2p/paths.cjs");
const { Hosts } = require("../src/p2p/hosts.cjs");
const { XpGuard } = require("../src/p2p/xp-guard.cjs");
const { LoginTokens } = require("../src/login-tokens.cjs");

function stunRequest() {
  const request = Buffer.alloc(20);
  request.writeUInt16BE(1, 0);
  request.writeUInt32BE(0x2112a442, 4);
  randomBytes(12).copy(request, 8);
  return request;
}

async function socket(t) {
  const created = dgram.createSocket("udp4");
  created.bind(0, "127.0.0.1");
  await once(created, "listening");
  t.after(() => created.close());
  const received = [];
  created.on("message", message => { received.push(message); created.emit("queued"); });
  created.next = async () => {
    const deadline = AbortSignal.timeout(2000);
    while (!received.length) await once(created, "queued", { signal: deadline });
    return received.shift();
  };
  created.received = received;
  return created;
}

test("STUN answers carry the sender's public address and ignore other messages", () => {
  const request = stunRequest();
  const answer = stunAnswer(request, { address: "203.0.113.77", port: 50123 });
  assert.equal(answer.readUInt16BE(0), 0x0101);
  assert.deepEqual(answer.subarray(4, 20), request.subarray(4));
  assert.equal(answer.readUInt16BE(26) ^ 0x2112, 50123);
  const octets = [...answer.subarray(28)].map((byte, index) => byte ^ [0x21, 0x12, 0xa4, 0x42][index]);
  assert.deepEqual(octets, [203, 0, 113, 77]);
  assert.equal(stunAnswer(request.subarray(0, 19), { address: "203.0.113.77", port: 1 }), null);
  assert.equal(stunAnswer(Buffer.alloc(20), { address: "203.0.113.77", port: 1 }), null);
});

test("bind frames are signed per path", () => {
  const path = randomBytes(8), key = randomBytes(32);
  const frame = bindFrame(path, key, 1, 77);
  assert.deepEqual(readBind(frame, key), { role: 1, counter: 77n });
  assert.equal(readBind(frame, randomBytes(32)), null);
  frame[9] = 0;
  assert.equal(readBind(frame, key), null, "the role is signed");
  // The format shared with server/gameserver/src/peer/frames.rs.
  assert.equal(bindFrame(Buffer.alloc(8, 0x11), Buffer.alloc(32, 0x22), 1, 5).toString("hex"),
    "231111111111111111010000000000000005" + createHmac("sha256", Buffer.alloc(32, 0x22))
      .update(Buffer.from("231111111111111111010000000000000005", "hex")).digest("hex").slice(0, 32));
});

test("the relay forwards only between a path's two bound addresses, within its places and rate", { timeout: 10000 }, async t => {
  let now = 1000;
  const relay = new Datagrams({ port: 0, host: "127.0.0.1", maxRelayed: 1, relayKbit: 80, clock: () => now });
  const [port] = await relay.listen();
  t.after(() => relay.close());
  const [host, member, stranger] = [await socket(t), await socket(t), await socket(t)];
  const id = randomBytes(8), key = randomBytes(32);
  const data = text => Buffer.concat([Buffer.from([DATA]), id, Buffer.from(text)]);
  const bind = (from, role, counter, secret = key) => from.send(bindFrame(id, secret, role, counter), port, "127.0.0.1");

  host.send(stunRequest(), port, "127.0.0.1");
  assert.equal((await host.next()).readUInt16BE(26) ^ 0x2112, host.address().port);

  assert.equal(relay.allow(id, key), true);
  assert.equal(relay.allow(randomBytes(8), key), false, "every place is taken");
  bind(host, 0, 1);
  assert.equal((await host.next())[0], 0x24);
  bind(member, 1, 1);
  assert.equal((await member.next())[0], 0x24);
  member.send(data("hello"), port, "127.0.0.1");
  assert.deepEqual(await host.next(), data("hello"));
  host.send(data("welcome"), port, "127.0.0.1");
  assert.deepEqual(await member.next(), data("welcome"));

  // A stranger can neither send into the path nor take a side with a wrong key or a recorded frame.
  stranger.send(data("intrusion"), port, "127.0.0.1");
  bind(stranger, 1, 2, randomBytes(32));
  bind(stranger, 1, 1);
  host.send(data("still here"), port, "127.0.0.1");
  assert.deepEqual(await member.next(), data("still here"));
  assert.equal(stranger.received.length + host.received.length, 0);

  // 80 kbit/s with two seconds of burst is 20 kB.
  for (let n = 0; n < 30; n++) host.send(data("x".repeat(991)), port, "127.0.0.1");
  await new Promise(resolve => setTimeout(resolve, 200));
  assert.ok(member.received.length >= 19 && member.received.length <= 20, `${member.received.length} packets passed`);
  now += 1000;
  member.received.length = 0;
  host.send(data("later"), port, "127.0.0.1");
  assert.deepEqual(await member.next(), data("later"));

  relay.revoke(id);
  assert.equal(relay.allow(randomBytes(8), key), true);
});

test("home network addresses are told only to players behind the same router", () => {
  const peer = (local, ...addresses) => ({ local: [local], addresses });
  const anna = peer("192.168.1.10:50000", "203.0.113.5:50000");
  const ben = peer("192.168.1.11:50001", "203.0.113.5:61000");
  const cleo = peer("192.168.1.12:50002", "198.51.100.9:50002");
  assert.deepEqual(candidates(anna, ben), ["192.168.1.10:50000", "203.0.113.5:50000"]);
  assert.deepEqual(candidates(anna, cleo), ["203.0.113.5:50000"]);
  // The server sees both through the same tunnel; only the public STUN answers tell them apart.
  const masked = (local, seen) => peer(local, "10.13.13.1:40000", seen);
  assert.deepEqual(candidates(masked("192.168.1.10:50000", "203.0.113.5:50000"), masked("192.168.1.12:50002", "198.51.100.9:50002")),
    ["203.0.113.5:50000"]);
  // Everyone on one computer or LAN with the server.
  assert.deepEqual(candidates(peer("192.168.1.10:50000", "127.0.0.1:50000"), peer("192.168.1.10:50001", "127.0.0.1:50001")),
    ["192.168.1.10:50000", "127.0.0.1:50000"]);
});

test("a login token only works from the address it was made from", () => {
  const session = { address: "203.0.113.5", claims: {} }, rejected = [];
  const issued = new Map([["token", session], ["legacy", { claims: {} }]]);
  assert.equal(new LoginTokens(issued, "203.0.113.5").get("token"), session);
  const elsewhere = new LoginTokens(issued, "198.51.100.9", found => rejected.push(found));
  assert.equal(elsewhere.get("token"), undefined);
  assert.deepEqual(rejected, [session]);
  assert.equal(elsewhere.get("unknown"), undefined);
  assert.equal([...elsewhere.values()].length, 2);
});

test("hosts cannot report more experience than play can earn", () => {
  let now = 0;
  const guard = new XpGuard({ clock: () => now });
  const account = guard.account();
  now = 20_000;
  assert.equal(guard.player(account, "a", 500), 0, "too short");
  now = 120_000;
  assert.equal(guard.player(account, "a", 2000), 2000);
  assert.equal(guard.player(account, "a", 2000), 1000, "1500 a minute");
  now = 600_000;
  const result = guard.result(account, "a", { xpGained: 99999, playtimeSeconds: 9999, weaponXp: { X: 99999 }, characterXp: { Y: 50 }, kills: 3 });
  assert.equal(result.xpGained, 12000);
  assert.equal(result.playtimeSeconds, 615);
  assert.deepEqual(result.weaponXp, { X: 15000 });
  assert.deepEqual(result.characterXp, { Y: 50 });
  assert.equal(result.kills, 3);
  const statDeltas = Object.fromEntries(Array.from({ length: 150 }, (_, i) => [`S${i}`, 2]));
  assert.deepEqual(guard.result(account, "a", { statDeltas }).statDeltas, statDeltas, "every statistic of a match is kept");
  const left = guard.leave(account, { playtimeSeconds: 9999, kills: 999, statDeltas: { ...statDeltas, S0: 1e6 }, statBests: { B: 7 } });
  assert.deepEqual(left, { playtimeSeconds: 615, kills: 250, statDeltas: { ...statDeltas, S0: 50_000 }, statBests: { B: 7 } });
  // The hourly ceiling spans matches.
  for (const until of [1, 2, 3]) { const next = guard.account(now); now += 1_200_000; guard.player(next, "a", 25000); assert.ok(until); }
  assert.ok(guard.hour("a").used <= 60_000);
});

function fixture({ relay = true } = {}) {
  const game = { now: 0, timers: [], logs: [], grants: [], menus: [] };
  const schedule = (action, ms) => game.timers.push({ action, at: game.now + ms });
  game.advance = ms => {
    const until = game.now + ms;
    for (;;) {
      const due = game.timers.filter(timer => timer.at <= until).sort((a, b) => a.at - b.at)[0];
      if (!due) break;
      game.timers.splice(game.timers.indexOf(due), 1);
      game.now = Math.max(game.now, due.at);
      due.action();
    }
    game.now = until;
  };
  const peers = new Map(), clock = () => game.now;
  const places = new Set();
  const datagrams = { allow: id => relay && Boolean(places.add(id.toString("hex"))), revoke: id => places.delete(id.toString("hex")) };
  const paths = new Paths({ datagrams });
  const hosts = new Hosts({ peers, paths, clock, schedule, log: (event, fields) => game.logs.push({ event, ...fields }),
    guard: new XpGuard({ clock }), grant: async line => { game.grants.push(line); } });
  hosts.allocations = { running: new Map(), tick() {}, abandon: id => game.menus.push(id), sendToMenu: (record, players) => game.menus.push(...players.map(p => p.profile)) };
  const add = (name, options = {}) => {
    const peer = { profile: name, name, build: "b", connected: true, heardAt: 0, nat: "cone", latency: 20, allowHosting: true, maps: new Set(["arena"]),
      gamePort: 1000 + peers.size, tunnelPort: 2000 + peers.size, addresses: [`203.0.113.${peers.size + 1}:5000`], local: [], sent: [],
      paths: new Set(), hosting: new Set(), ended: new Map(), send(message) { this.sent.push(message); }, ...options };
    peers.set(name, peer);
    return peer;
  };
  const lobby = (...names) => ({ id: "lobby", build: "b", map: "arena", mode: "tdm", members: new Map(names.map(name => [name, { profile: name, name }])) });
  const direct = (host, member, rtt) => {
    for (const path of paths.open.values()) if (path.host === host && path.member === member)
      paths.report(member, { path: path.name, state: "direct", rtt });
  };
  const begin = election => {
    const record = { id: "match", build: "b", players: election.members.map(peer => ({ profile: peer.profile, state: "playing" })) };
    hosts.allocations.running.set("match", record);
    return hosts.begin(record, election);
  };
  return { ...game, game, peers, paths, hosts, add, lobby, direct, begin, places };
}

test("the player who reaches everyone fastest hosts; the other paths close", () => {
  const { game, add, lobby, direct, hosts, paths, begin } = fixture();
  const [anna, ben, cleo] = [add("anna"), add("ben"), add("cleo", { allowHosting: false })];
  const election = hosts.prepare(lobby("anna", "ben", "cleo"));
  assert.equal(election.state, "pending");
  assert.equal(paths.open.size, 4, "two candidates with two others each");
  direct(anna, ben, 40); direct(anna, cleo, 90); direct(ben, anna, 40);
  game.advance(500);
  assert.equal(election.state, "pending", "one path is still open");
  direct(ben, cleo, 30);
  assert.equal(election.state, "ready");
  assert.equal(election.host, ben);
  assert.equal(paths.open.size, 2);
  assert.ok(cleo.sent.some(message => message.t === "close"));
  const hosted = begin(election);
  assert.deepEqual(hosts.endpoint(ben, "ben"), { address: "127.0.0.1", port: ben.gamePort, connectionType: 1 });
  assert.equal(hosts.endpoint(ben, "cleo").port, cleo.tunnelPort);
  assert.deepEqual([...hosted.paths.keys()].sort(), ["anna", "cleo"]);
  assert.equal(cleo.sent.at(-1).t, "use");
});

test("players without a direct connection use the relay, and leave the lobby when it is off", () => {
  for (const relay of [true, false]) {
    const { game, add, lobby, direct, hosts, places } = fixture({ relay });
    const [anna, ben, cleo] = [add("anna"), add("ben", { allowHosting: false }), add("cleo", { allowHosting: false, nat: "symmetric" })];
    const waiting = lobby("anna", "ben", "cleo"), election = hosts.prepare(waiting);
    direct(anna, ben, 25);
    game.advance(3000);
    assert.equal(election.state, "ready");
    assert.equal(election.host, anna);
    assert.deepEqual(election.unreachable, relay ? [] : ["cleo"]);
    assert.equal(places.size, relay ? 1 : 0);
    assert.equal(cleo.sent.some(message => message.t === "relay"), relay);
    if (relay) continue;
    waiting.members.delete("cleo");
    hosts.rosterShrank(waiting, election);
    assert.equal(hosts.chosen(waiting), election, "the others still play");
  }
});

test("a lobby waits for a host and says why; a lone player always hosts", () => {
  const { add, lobby, hosts } = fixture();
  add("anna", { allowHosting: false });
  add("ben", { allowHosting: false });
  add("cleo", { maps: new Set() });
  assert.match(hosts.prepare(lobby("anna", "ben")).reason, /can host/);
  assert.match(hosts.reason(lobby("cleo")), /map's data/);
  assert.match(hosts.reason(lobby("anna", "dora")), /dora|undefined/);
  const alone = hosts.prepare({ ...lobby("anna"), id: "alone" });
  assert.equal(alone.state, "ready");
  assert.equal(alone.host.name, "anna");
});

test("losing the host ends the match with the last reported experience", async () => {
  const { game, add, lobby, direct, hosts, paths, begin } = fixture();
  const [anna, ben, cleo] = [add("anna"), add("ben", { allowHosting: false }), add("cleo", { allowHosting: false })];
  const election = hosts.prepare(lobby("anna", "ben", "cleo"));
  direct(anna, ben, 20); direct(anna, cleo, 20);
  game.advance(500);
  const hosted = begin(election);
  for (const name of ["anna", "ben", "cleo"]) hosts.account(hosted, name);
  game.advance(300_000);
  const weapon = "A".repeat(32);
  hosts.reportProgress(anna, { match: "match", players: { ben: { xp: 900, weapons: { [weapon]: 300, bad: 5 } }, cleo: { xp: 99999 }, zoe: { xp: 5 } } });
  hosts.reportProgress(ben, { match: "match", players: { ben: { xp: 5000 } } });
  anna.heardAt = game.now;
  const route = [...paths.open.values()];
  // One player losing the host is that player's problem while this server still hears the host.
  paths.report(ben, { path: route.find(path => path.member === ben).name, state: "lost" });
  anna.heardAt = game.now + 4000;
  game.advance(4000);
  assert.deepEqual(game.menus, []);
  // Both lose it and the host goes silent: the match ends within seconds.
  paths.report(cleo, { path: route.find(path => path.member === cleo).name, state: "lost" });
  game.advance(4000);
  assert.deepEqual(game.menus, ["match"]);
  await new Promise(setImmediate);
  // 306.5 seconds at 1500 a minute.
  assert.deepEqual(game.grants.sort(), [`grant-weapon-xp ben ${weapon} 300`, "grant-xp ben 900", "grant-xp cleo 7663"].sort());
  assert.equal(anna.hosting.size, 0);
  assert.equal(paths.open.size, 2, "paths outlive the match while players move on");
  game.advance(10_000);
  assert.equal(paths.open.size, 0);
  assert.ok(hosts.penalty(anna) > 0, "a host that dropped a match is chosen less often");
});

test("a late joiner who cannot reach the host goes back to the menu", () => {
  const { game, add, lobby, hosts, begin } = fixture({ relay: false });
  add("anna");
  const hosted = begin(hosts.prepare(lobby("anna")));
  add("ben");
  assert.equal(hosts.canJoin(hosted.record, ["ben"]), true);
  hosted.record.players.push({ profile: "ben", state: "loading" });
  hosts.join(hosted.record, ["ben"]);
  game.advance(5900);
  assert.deepEqual(game.menus, []);
  game.advance(200);
  assert.deepEqual(game.menus, ["ben"]);
});
