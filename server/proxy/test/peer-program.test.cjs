"use strict";
// The real peer program against the real hub: link, rules, hole punching through simulated routers and the
// relay. Runs when the program is built (cargo build --release).
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawn } = require("node:child_process");
const { createHash, randomUUID, X509Certificate } = require("node:crypto");
const { Hub, RULES } = require("../src/p2p/hub.cjs");
const { startRouters } = require("../../../tools/nat-simulator.cjs");

const ROOT = path.resolve(__dirname, "../../..");
const CERT = path.join(ROOT, "server/certs/probe-server.pem");
const PROGRAM = process.env.XD_TEST_PEER_PROGRAM ?? path.join(ROOT, `build/cargo/release/battlecat-gameserver${process.platform === "win32" ? ".exe" : ""}`);
const skip = (!fs.existsSync(CERT) && "run the certificate provisioner first") || (!fs.existsSync(PROGRAM) && "build the game server first");
const BUILD = "main_1963";
const rules = { XD_GAMESERVER_MAP: "bc_frontend", XD_GAMESERVER_WORLD: "menu", XD_GAMESERVER_TICK_RATE: "30",
  XD_GAMESERVER_HIT_CHECKS: "Block", XD_GAMESERVER_NOCLIP_LOCK: "Log", XD_MATCH_BOTS: "Off" };

async function until(check, what, timeout = 8000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const value = check();
    if (value) return value;
    await new Promise(resolve => setTimeout(resolve, 20));
  }
  throw Error(`timed out waiting for ${what}`);
}

async function service(t) {
  const pin = createHash("sha256").update(new X509Certificate(fs.readFileSync(CERT)).publicKey.export({ type: "spki", format: "der" })).digest("hex");
  const logs = [], programs = [], folder = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-peer-"));
  const hub = new Hub({ state: { issuedTokens: new Map(), matches: new Map() }, log: (event, fields) => logs.push({ event, ...fields }),
    settings: { matchKey: Buffer.alloc(32, 1), listenAddress: "127.0.0.1", maxConnections: 32, p2p: { port: 0, relay: true, maxRelayed: 8, relayKbit: 4000,
      stunServers: [], tlsCert: CERT, tlsKey: CERT.replace(".pem", "-key.pem"), rules, xpLimits: {} } },
    authority: { verifyAccess: token => /^Player\d+$/u.test(token) ? { profile: randomUUID(), name: token } : null, allowsBuild: build => build === BUILD },
    run: async () => ({}), backend: async () => ({}) });
  const port = await hub.listen();
  const routers = await startRouters({ serverPorts: [port, port + 1] });
  t.after(async () => {
    for (const program of programs) program.kill();
    await hub.close();
    await routers.close();
    await new Promise(resolve => setTimeout(resolve, 200));
    fs.rmSync(folder, { recursive: true, force: true });
  });
  async function play(name, { router, key = pin, token = name } = {}) {
    const program = spawn(PROGRAM, ["peer", "--server", `127.0.0.1:${port}`, "--key", key, "--build", BUILD, "--data", path.join(ROOT, "data"),
      "--log", path.join(folder, name)], { stdio: ["pipe", "pipe", "ignore"], env: { ...process.env, BATTLECAT_ACCESS_TOKEN: token,
      ...(router ? { BATTLECAT_P2P_TEST_NAT: `127.0.0.1:${routers.ports[router]}` } : {}) } });
    programs.push(program);
    let output = "";
    program.stdout.on("data", chunk => { output += chunk; });
    program.exited = new Promise(resolve => program.on("exit", resolve));
    const line = await until(() => /^(ready|failed) (.+)\r?\n/mu.exec(output), `${name}'s program`, 20000);
    return { program, state: line[1], detail: line[2], peer: [...hub.peers.values()].find(peer => peer.name === name) };
  }
  return { hub, logs, play, routers };
}

test("the program introduces its PC and stops with its game", { skip }, async t => {
  assert.ok(Object.keys(rules).every(name => RULES.includes(name)));
  const { hub, play } = await service(t);
  const { program, state, detail, peer } = await play("Player1", { router: "cone" });
  assert.equal(state, "ready", detail);
  assert.equal(JSON.parse(detail).gamePort, peer.gamePort);
  assert.deepEqual([peer.nat, peer.addresses.length, peer.allowHosting], ["cone", 1, true]);
  const game = spawn(process.execPath, ["-e", "setTimeout(() => {}, 700)"]);
  program.stdin.write(`game ${game.pid}\n`);
  await program.exited;
  assert.equal(hub.peers.size, 0, "it said goodbye");
});

test("the program explains why it cannot play", { skip }, async t => {
  const { play } = await service(t);
  const refused = await play("Player1", { token: "expired" });
  assert.deepEqual([refused.state, /Sign in again/u.test(refused.detail)], ["failed", true], refused.detail);
  const impostor = await play("Player2", { key: "00".repeat(32) });
  assert.deepEqual([impostor.state, /not trusted/u.test(impostor.detail)], ["failed", true], impostor.detail);
});

for (const [host, member, expected] of [["open", "symmetric", "direct"], ["cone", "cone", "direct"], ["cone", "strict", "relay"],
  ["symmetric", "symmetric", "relay"]])
  test(`player behind a "${member}" router, host behind "${host}": ${expected}`, { skip }, async t => {
    const { hub, play, logs } = await service(t);
    const [first, second] = await Promise.all([play("Player1", { router: host }), play("Player2", { router: member })]);
    assert.deepEqual([first.state, second.state], ["ready", "ready"], `${first.detail} ${second.detail}`);
    const started = Date.now(), route = hub.paths.create(first.peer, second.peer);
    if (expected === "relay") {
      await new Promise(resolve => setTimeout(resolve, 1500));
      assert.notEqual(route.state, "direct");
      hub.paths.relayThrough(route);
    }
    await until(() => route.state === expected, `a ${expected} path (${JSON.stringify(logs.slice(-4))})`);
    assert.ok(Number.isFinite(route.rtt) && route.rtt < 500, `${route.rtt} ms`);
    if (expected === "direct") assert.ok(Date.now() - started < 1500, "punching is quick");
  });
