"use strict";
// Independent PoW/TLS client. Update the golden file only for intentional wire changes.
const test = require("node:test");
const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const net = require("node:net");
const os = require("node:os");
const path = require("node:path");
const tls = require("node:tls");
const { once } = require("node:events");
const { spawn } = require("node:child_process");
const { pathToFileURL } = require("node:url");

const SERVER = path.resolve(__dirname, "../..");
const CERTS = process.env.XD_TEST_CERT_DIR ?? path.join(SERVER, "certs");
const GOLDEN = path.join(__dirname, "golden/proxy-e2e.json");
const BUILD = "s02_65";

function varint(value) {
  const out = [];
  do {
    out.push((value % 128) | (value >= 128 ? 128 : 0));
    value = Math.floor(value / 128);
  } while (value);
  return Buffer.from(out);
}
const string = (text) => Buffer.concat([varint(Buffer.byteLength(text)), Buffer.from(text)]);
const frame = (payload) => Buffer.concat([varint(payload.length * 2), payload]);
const message = (opcode, body = Buffer.alloc(0)) => frame(Buffer.concat([varint(opcode), body]));

class Reader {
  constructor(data) { this.data = data; this.offset = 0; }
  number() {
    let value = 0;
    for (let shift = 0; ; shift += 7) {
      const byte = this.data[this.offset++];
      assert.ok(byte !== undefined, "truncated varint");
      value += (byte & 127) * 2 ** shift;
      if (!(byte & 128)) return value;
    }
  }
  bytes(length) {
    assert.ok(this.offset + length <= this.data.length, "truncated bytes");
    return this.data.subarray(this.offset, (this.offset += length));
  }
  string() { return this.bytes(this.number()).toString("utf8"); }
  rest() { return this.bytes(this.data.length - this.offset); }
}

/// Splits complete frames off the front of a buffer: [{ control, payload }], remainder.
function frames(buffer) {
  const out = [];
  for (;;) {
    const r = new Reader(buffer);
    let header;
    try { header = r.number(); } catch { break; }
    const length = Math.floor(header / 2);
    if (buffer.length - r.offset < length) break;
    out.push({ control: header & 1, payload: buffer.subarray(r.offset, r.offset + length) });
    buffer = buffer.subarray(r.offset + length);
  }
  return [out, buffer];
}

function lz4Block(data) {
  const prefix = [Math.min(data.length, 15) << 4];
  if (data.length >= 15) {
    let rest = data.length - 15;
    for (; rest >= 255; rest -= 255) prefix.push(255);
    prefix.push(rest);
  }
  const block = Buffer.concat([Buffer.from(prefix), data]);
  const head = Buffer.alloc(2);
  head.writeUInt16LE(block.length);
  return Buffer.concat([head, block]);
}

function lz4Decode(data, history) {
  const out = [];
  let i = 0;
  const length = (start) => {
    let n = start;
    if (start === 15) for (let b = 255; b === 255; n += b) b = data[i++];
    return n;
  };
  while (i < data.length) {
    const token = data[i++];
    const literals = length(token >> 4);
    out.push(...data.subarray(i, (i += literals)));
    if (i >= data.length) break;
    const offset = data.readUInt16LE(i);
    i += 2;
    const match = length(token & 15) + 4;
    for (let k = 0; k < match; k++) {
      const index = history.length + out.length - offset;
      out.push(index < history.length ? history[index] : out[index - history.length]);
    }
  }
  return Buffer.from(out);
}

/// Solves the proxy's proof of work on a fresh TCP socket, then starts TLS.
async function connect(port) {
  const socket = net.connect(port, "127.0.0.1");
  await once(socket, "connect");
  let received = Buffer.alloc(0);
  const onData = (chunk) => { received = Buffer.concat([received, chunk]); };
  socket.on("data", onData);
  const until = async (ready) => {
    for (let wait = 0; !ready(); wait++) {
      assert.ok(wait < 200, "timed out waiting for the proxy");
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
  };
  await until(() => frames(received)[0].length > 0);
  const [[challengeFrame]] = frames(received);
  const r = new Reader(challengeFrame.payload);
  assert.deepEqual([r.number(), r.number()], [1, 1], "PoW opcode and difficulty");
  const challenge = r.bytes(r.number());
  let solution;
  for (let n = 0; ; n++) {
    solution = Buffer.alloc(4);
    solution.writeUInt32LE(n);
    if (crypto.createHash("sha256").update(challenge).update(solution).digest().readUInt32BE(0) <= 0x80000000) break;
  }
  received = Buffer.alloc(0);
  socket.write(frame(Buffer.concat([Buffer.from([1, 0, 4]), solution])));
  await until(() => received.length >= 3);
  const verdict = received.toString("hex");
  socket.off("data", onData);
  const secured = tls.connect({ socket, rejectUnauthorized: false });
  await once(secured, "secureConnect");
  return { socket: secured, verdict, challengeLength: challenge.length };
}

function inbox(socket, compressed) {
  const state = { messages: [], pending: Buffer.alloc(0), blocks: Buffer.alloc(0), history: Buffer.alloc(0), closed: false };
  socket.on("data", (chunk) => {
    let data = chunk;
    if (compressed) {
      state.blocks = Buffer.concat([state.blocks, chunk]);
      const decoded = [];
      while (state.blocks.length >= 2) {
        const size = state.blocks.readUInt16LE(0) & 0x1fff;
        if (state.blocks.length < 2 + size) break;
        const block = lz4Decode(state.blocks.subarray(2, 2 + size), state.history);
        state.history = Buffer.concat([state.history, block]).subarray(-65536);
        decoded.push(block);
        state.blocks = state.blocks.subarray(2 + size);
      }
      data = Buffer.concat(decoded);
    }
    const [complete, rest] = frames(Buffer.concat([state.pending, data]));
    state.pending = rest;
    state.messages.push(...complete);
  });
  socket.on("close", () => { state.closed = true; });
  socket.on("error", () => {});
  state.next = async (count = 1) => {
    for (let wait = 0; state.messages.length < count; wait++) {
      assert.ok(wait < 300, `timed out waiting for ${count} message(s), have ${state.messages.length}`);
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    return state.messages.splice(0, count);
  };
  state.closedSoon = async () => {
    for (let wait = 0; !state.closed; wait++) {
      assert.ok(wait < 300, "the proxy kept the connection open");
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
  };
  return state;
}

function hexOf(messages) {
  return messages.map(({ control, payload }) => `${control}:${payload.toString("hex")}`);
}

async function gameTicket(directory) {
  const { createAuthService } = await import(pathToFileURL(path.join(SERVER, "backend/src/auth/service.js")));
  const auth = createAuthService({ directory, mode: "open" });
  try {
    const session = auth.connect("ProxyTester", "127.0.0.1");
    const bootstrap = auth.issueGameTicket(session.accessToken, BUILD).ticket;
    return auth.gameSession(bootstrap, BUILD, true).ticket;
  } finally {
    await auth.close();
  }
}

test("the proxy serves PoW-gated TLS, its list, pings and channel services", { timeout: 60_000 }, async (t) => {
  if (!fs.existsSync(path.join(CERTS, "proxy-server.pem"))) {
    t.skip(`no proxy certificate in ${CERTS}; run tools/provision-certificates.py`);
    return;
  }
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "xdr-proxy-e2e-"));
  let proxy;
  t.after(async () => {
    if (proxy && proxy.exitCode === null) {
      proxy.kill();
      await once(proxy, "exit");
    }
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
  });
  const ticket = await gameTicket(path.join(root, "data"));
  // Fixed ports: the proxy list encodes them.
  const base = 31370;
  const ports = { keyStore: base, proxyList: base + 1, main: base + 2, ping: base + 3 };
  const { sessionEnvironment } = require(path.join(SERVER, "config.cjs"));
  const env = {
    ...sessionEnvironment(path.join(root, "logs")),
    AUTH_MODE: "open",
    AUTH_DATA_DIRECTORY: path.join(root, "data"),
    XD_CERT_DIR: CERTS,
    XD_LISTEN_ADDRESS: "127.0.0.1",
    XD_PUBLIC_ADDRESS: "127.0.0.1",
    XD_KEY_STORE_PORT: String(ports.keyStore),
    XD_PROXY_LIST_PORT: String(ports.proxyList),
    XD_PROXY_PORT: String(ports.main),
    XD_PROXY_ID: "0",
    XD_MATCHMAKING_KEY: "11".repeat(32),
    XD_GAMESERVER_ENDPOINTS: "main_1963=127.0.0.1:20003,s02_65=127.0.0.1:20002",
    XD_GROUP_TOKEN_RESPONSE_DELAY_MS: "0",
    XD_PROXY_CONSOLE: "127.0.0.1:31374",
    // Fixed world endpoints; hub-e2e.test.cjs covers players' own PCs.
    XD_PEER_PORT: "",
  };
  proxy = spawn(process.execPath, [path.join(SERVER, "proxy/src/main.cjs"), path.join(root, "proxy"),
    "--proxy-list", "--pow-tls", "--compressed-main", "--persistent"], { env, stdio: ["ignore", "ignore", "pipe"] });
  let stderr = "";
  proxy.stderr.on("data", (chunk) => { stderr += chunk; });
  for (let wait = 0; ; wait++) {
    const log = path.join(root, "proxy", "proxy.ndjson");
    const listening = fs.existsSync(log) ? fs.readFileSync(log, "utf8").split("\n").filter((line) => line.includes('"listening"')).length : 0;
    if (listening === 4) break;
    assert.ok(wait < 300 && proxy.exitCode === null, `proxy did not start: ${stderr}`);
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  const golden = {};

  const control = net.connect(31374, "127.0.0.1");
  await once(control, "connect");
  try {
    const answer = once(control, "data");
    control.write("help\n");
    const [line] = await answer;
    assert.ok(JSON.parse(line.toString().slice(3)).some(command => command.startsWith("menu <profile>")));
  } finally {
    control.destroy();
  }

  // Key store: PoW and TLS, then silence.
  const keyStore = await connect(ports.keyStore);
  assert.equal(keyStore.challengeLength, 32);
  golden.powVerdict = keyStore.verdict;
  keyStore.socket.destroy();

  // Proxy list: sent unrequested after TLS.
  const list = await connect(ports.proxyList);
  const listInbox = inbox(list.socket, false);
  golden.proxyList = hexOf(await listInbox.next(2));
  list.socket.destroy();

  // Ping service: a ready message, then echoes.
  const ping = await connect(ports.ping);
  const pingInbox = inbox(ping.socket, false);
  golden.pingReady = hexOf(await pingInbox.next());
  ping.socket.write(message(1, Buffer.from([0x12, 0x34, 0x56])));
  golden.pingReply = hexOf(await pingInbox.next());
  ping.socket.destroy();

  const main = await connect(ports.main);
  const box = inbox(main.socket, true);
  const send = (payload) => main.socket.write(lz4Block(frame(payload)));
  golden.mainAnnouncements = hexOf(await box.next(9));
  let requestId = 40;
  const open = async (name, service) => {
    send(Buffer.concat([Buffer.from([0]), varint(++requestId), string(name), string(service)]));
    const [reply] = await box.next();
    const r = new Reader(reply.payload);
    assert.equal(r.number(), 1, "channel open result");
    assert.equal(r.number(), requestId);
    return { channel: r.number(), accepted: r.bytes(1)[0], hex: reply.payload.toString("hex") };
  };
  const data = (channel, opcode, body) => {
    const payload = message(opcode, body);
    send(Buffer.concat([Buffer.from([3]), varint(channel), varint(payload.length), payload]));
  };
  const reply = async () => {
    const [{ payload }] = await box.next();
    const r = new Reader(payload);
    assert.equal(r.number(), 3, "channel data");
    const channel = r.number();
    const inner = r.bytes(r.number());
    const [[response]] = frames(inner);
    const body = new Reader(response.payload);
    return { channel, opcode: body.number(), body: body.rest(), hex: payload.toString("hex") };
  };

  golden.rejectedOpen = (await open("auth", "someone-else")).hex;
  const auth = await open("auth", "revival-local-auth");
  golden.authOpen = auth.hex;
  data(auth.channel, 0, Buffer.concat([string(ticket), Buffer.alloc(9, 1), varint(1), string("en-US"), string("en"), string("US")]));
  const login = await reply();
  assert.equal(login.channel, auth.channel);
  assert.equal(login.opcode, 1, "login result");
  const loginReader = new Reader(login.body);
  assert.equal(loginReader.number(), 0, "login succeeded");
  const token = loginReader.string();
  const remaining = loginReader.number();
  assert.ok(token.length >= 32 && remaining > 86300 && remaining <= 86400, "the lease runs until the backend session ends");
  const lease = Buffer.concat([string(token), varint(remaining), varint(0), varint(0)]);

  const group = await open("group", "revival-local-group");
  golden.groupOpen = group.hex;
  data(group.channel, 0, Buffer.concat([lease, varint(0)]));
  golden.groupHello = (await reply()).hex;
  const party = Buffer.from("11111111111111111111111111111111", "hex");
  const profileGuid = Buffer.from("00112233445566778899aabbccddeeff", "hex");
  data(group.channel, 42, Buffer.concat([party, profileGuid]));
  // The play token carries a freshly signed "menu" ticket (random nonce + expiry), so it is not a
  // stable golden; validate its structure instead: the xdr.menu. ticket prefix and the pvp_zone instance.
  const playToken = (await reply()).hex;
  assert.match(playToken, /7864722e6d656e752e/, "group play token carries a menu ticket (xdr.menu.)");
  assert.match(playToken, /7076705f7a6f6e65/, "group play token targets the pvp_zone menu instance");

  const serverList = await open("server_list", "revival-local-server_list");
  data(serverList.channel, 0, lease);
  golden.serverListHello = (await reply()).hex;

  const messaging = await open("messaging", "revival-local-messaging");
  data(messaging.channel, 0, lease);
  const match = await open("pvp_match", "revival-local-pvp_match");
  data(match.channel, 0, Buffer.concat([string("unknown-login"), varint(3600), varint(0), varint(0)]));
  golden.matchRejected = (await reply()).hex;

  const profile = await open("profile_client", "revival-local-profile");
  data(profile.channel, 0, Buffer.concat([lease, varint(0)]));
  data(profile.channel, 1, Buffer.concat([varint(7), varint(0)]));
  const profiles = await reply();
  assert.equal(profiles.opcode, 2, "profile list result");
  assert.equal(new Reader(profiles.body).number(), 7, "request ID");

  // A late match-chat subscription can arrive while the game is joining the menu.
  const chat = await open("chat", "revival-local-chat");
  assert.equal(chat.accepted, 1);
  data(chat.channel, 0, Buffer.concat([string("system_pvpAll_00000000-0000-4000-8000-000000000001"), lease, varint(0)]));

  send(Buffer.from([9]));
  golden.keepAlive = hexOf(await box.next());

  // A closed channel no longer accepts data; the proxy drops the connection.
  send(Buffer.concat([Buffer.from([2]), varint(messaging.channel)]));
  data(messaging.channel, 1, Buffer.alloc(0));
  await box.closedSoon();
  assert.equal(box.messages.length, 0, "messaging hello and register stay unanswered");

  // Compressed blocks with reserved flag bits are rejected.
  const flagged = await connect(ports.main);
  const flaggedBox = inbox(flagged.socket, true);
  await flaggedBox.next(9);
  flagged.socket.write(Buffer.from([0x01, 0x20, 0x00]));
  await flaggedBox.closedSoon();

  if (process.env.XD_UPDATE_GOLDEN) {
    fs.mkdirSync(path.dirname(GOLDEN), { recursive: true });
    fs.writeFileSync(GOLDEN, JSON.stringify(golden, null, 2) + "\n");
  }
  assert.deepEqual(golden, JSON.parse(fs.readFileSync(GOLDEN, "utf8")));
});
