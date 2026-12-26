"use strict";
// Official Extension VPS Worker Hub.
// Community-provided VPS servers under BattleCat team SSH control run `battlecat-gameserver worker`
// and connect here over TLS, authenticated with a shared secret. They act as regional dedicated
// game servers behind this main server's single unified auth, party, friends, and matchmaking pool.
const fs = require("node:fs");
const net = require("node:net");
const path = require("node:path");
const tls = require("node:tls");
const { createHash, randomBytes, timingSafeEqual } = require("node:crypto");
const { issueTicket, openTicket } = require("./tickets.cjs");

const PROTOCOL = 1;
const MAX_LINE = 1 << 20;
const MAX_UNSENT = 8 << 20;
const HELLO_MS = 10_000;
const SILENT_MS = 20_000;
const CONSOLE_TIMEOUT_MS = 5000;
const MAX_CONSOLE_ANSWER = 1 << 20;
const ID_PATTERN = /^[a-z0-9][a-z0-9._-]{0,31}$/iu;
const HOST_PATTERN = /^[A-Za-z0-9][A-Za-z0-9.-]{0,252}$/u;

function sha256(text) {
  return createHash("sha256").update(String(text ?? ""), "utf8").digest();
}

function secretsEqual(a, b) {
  if (!a || !b) return false;
  return timingSafeEqual(sha256(a), sha256(b));
}

function validPort(value) {
  return Number.isInteger(value) && value >= 1 && value <= 65535;
}

/// Sends one command line to a loopback console (e.g. backend) and parses its `ok <json>` reply.
function askConsole(address, line) {
  const separator = address.lastIndexOf(":");
  return new Promise((resolve, reject) => {
    const socket = net.connect(Number(address.slice(separator + 1)), address.slice(0, separator), () => socket.write(`${line}\n`));
    const chunks = [];
    let length = 0;
    const fail = (message) => { socket.destroy(); reject(Error(message)); };
    socket.setTimeout(CONSOLE_TIMEOUT_MS, () => fail("The backend console did not answer"));
    socket.on("error", () => fail("The backend console is not available"));
    socket.on("close", () => reject(Error("The backend console closed the request")));
    socket.on("data", (chunk) => {
      chunks.push(chunk);
      length += chunk.length;
      if (length > MAX_CONSOLE_ANSWER) return fail("The backend console answer is too long");
      if (chunk.at(-1) !== 10) return;
      const answer = Buffer.concat(chunks).toString("utf8").trimEnd();
      const space = answer.indexOf(" ");
      socket.destroy();
      if (answer.slice(0, space) === "ok") resolve(JSON.parse(answer.slice(space + 1)));
      else reject(Error(answer.slice(space + 1)));
    });
  });
}

class ExtensionHub {
  constructor({ settings, state, run, backend = (line) => askConsole(settings.backendConsole, line), log = () => {}, clock = Date.now }) {
    this.settings = settings;
    this.ext = settings.extensions;
    this.state = state;
    this.run = run;
    this.backend = backend;
    this.log = log;
    this.clock = clock;
    this.workers = new Map();
    this.links = new Set();
    this.stateFile = path.join(settings.authDirectory, "extensions.json");
    this.server = null;
    this.timer = null;
  }

  get spilloverMs() {
    return this.ext?.spilloverMs ?? 20_000;
  }

  get localRegion() {
    return this.ext?.localRegion ?? "EU";
  }

  get localLabel() {
    return this.ext?.localLabel ?? "EU (Main)";
  }

  async listen() {
    if (!this.ext) return null;
    this.server = tls.createServer({
      cert: fs.readFileSync(this.ext.tlsCert),
      key: fs.readFileSync(this.ext.tlsKey),
      minVersion: "TLSv1.2",
    }, (socket) => this.accept(socket));
    this.server.on("tlsClientError", (error) => this.log("extension-tls-error", { code: error.code }));
    await new Promise((resolve, reject) => {
      this.server.once("error", reject);
      this.server.listen(this.ext.port, this.settings.listenAddress, resolve);
    });
    this.timer = setInterval(() => this.prune(), 2000).unref();
    this.publishState();
    this.log("extension-hub-listening", { port: this.port, localRegion: this.localRegion });
    return this.port;
  }

  get port() {
    return this.server?.address()?.port ?? this.ext?.port ?? null;
  }

  accept(socket) {
    this.links.add(socket);
    socket.setNoDelay(true);
    const link = { socket, worker: null, buffered: [], length: 0, watches: new Map() };
    const timer = setTimeout(() => { if (!link.worker) socket.destroy(); }, HELLO_MS).unref();
    socket.on("error", () => socket.destroy());
    socket.on("close", () => {
      clearTimeout(timer);
      this.links.delete(socket);
      for (const unwatch of link.watches.values()) unwatch();
      link.watches.clear();
      if (link.worker && this.workers.get(link.worker.id)?.socket === socket) {
        this.log("extension-disconnected", { id: link.worker.id, region: link.worker.region });
        this.workers.delete(link.worker.id);
        this.publishState();
      }
    });
    socket.on("data", (chunk) => {
      for (let start = 0; start < chunk.length;) {
        const end = chunk.indexOf(10, start);
        const part = chunk.subarray(start, end < 0 ? chunk.length : end);
        link.buffered.push(part);
        link.length += part.length;
        if (link.length > MAX_LINE) { socket.destroy(); return; }
        if (end < 0) break;
        const raw = Buffer.concat(link.buffered, link.length).toString("utf8");
        link.buffered.length = 0;
        link.length = 0;
        start = end + 1;
        this.receive(link, raw).catch((error) => {
          this.log("extension-message-error", { id: link.worker?.id, message: error.message });
          socket.destroy();
        });
      }
    });
  }

  send(socket, message) {
    if (!socket || socket.destroyed) return;
    if (socket.writableLength > MAX_UNSENT) { socket.destroy(); return; }
    socket.write(`${JSON.stringify(message)}\n`);
  }

  async receive(link, raw) {
    let message;
    try { message = JSON.parse(raw); } catch { throw Error("Invalid JSON from extension worker"); }
    if (!message || typeof message !== "object") throw Error("Invalid message from extension worker");
    if (!link.worker) {
      if (message.t !== "hello") throw Error("Expected hello from extension worker");
      this.handleHello(link, message);
      return;
    }
    const worker = link.worker;
    worker.heardAt = this.clock();
    if (message.t === "ping") {
      if (Number.isInteger(message.worlds) && message.worlds >= 0) worker.worlds = message.worlds;
      if (Number.isInteger(message.players) && message.players >= 0) worker.players = message.players;
      this.send(link.socket, { t: "pong", at: message.at });
      return;
    }
    if (message.t === "quit") {
      link.socket.end();
      return;
    }
    if (message.t === "ask") {
      const id = message.id;
      try {
        const ok = await this.handleAsk(worker, message.to, message.line);
        this.send(link.socket, { t: "answer", id, ok });
      } catch (error) {
        this.send(link.socket, { t: "answer", id, error: error.message });
      }
      return;
    }
    if (message.t === "watch") {
      const id = message.id;
      const handle = String(message.handle ?? "");
      if (link.watches.has(id)) link.watches.get(id)();
      const unwatch = this.state.matchmaking.watch(handle, (lobby) => {
        this.send(link.socket, { t: "event", id, value: lobby });
      });
      link.watches.set(id, unwatch);
      return;
    }
    if (message.t === "unwatch") {
      const id = message.id;
      link.watches.get(id)?.();
      link.watches.delete(id);
    }
  }

  handleHello(link, hello) {
    const refuse = (reason) => {
      this.send(link.socket, { t: "refused", reason });
      link.socket.end();
    };
    if (hello.protocol !== PROTOCOL) return refuse("Unsupported extension protocol version");
    if (!secretsEqual(hello.secret, this.ext.secret)) return refuse("Invalid extension secret");
    const id = String(hello.id ?? "").trim().toLowerCase();
    if (!ID_PATTERN.test(id) || id === "local" || id === "auto") return refuse("Invalid extension ID");
    const region = String(hello.region ?? "").trim().slice(0, 32);
    const label = String(hello.label ?? region).trim().slice(0, 64);
    const publicAddress = String(hello.publicAddress ?? "").trim();
    if (!region || !HOST_PATTERN.test(publicAddress) || ["0.0.0.0", "127.0.0.1"].includes(publicAddress)) {
      return refuse("Invalid extension region or public address");
    }
    const pingPort = Number(hello.pingPort);
    if (!validPort(pingPort)) return refuse("Invalid extension ping port");
    const rawEndpoints = hello.endpoints && typeof hello.endpoints === "object" ? hello.endpoints : null;
    if (!rawEndpoints) return refuse("Missing extension build endpoints");
    const endpoints = {};
    for (const [build, port] of Object.entries(rawEndpoints)) {
      const num = Number(port);
      if (/^[A-Za-z0-9_.-]{1,64}$/u.test(build) && validPort(num)) endpoints[build] = num;
    }
    if (!Object.keys(endpoints).length) return refuse("Extension must expose at least one build endpoint");
    const maxWorlds = Math.max(1, Math.min(100_000, Math.trunc(Number(hello.maxWorlds) || 256)));
    const version = String(hello.version ?? "").trim().slice(0, 64);
    if (this.ext.enforceVersion !== false && this.ext.requiredVersion && version !== this.ext.requiredVersion) {
      this.log("extension-version-rejected", { id, region, version: version || "unknown", required: this.ext.requiredVersion });
      return refuse(`Version mismatch: worker ${version || "unknown"} does not match required ${this.ext.requiredVersion}`);
    }
    const previous = this.workers.get(id);
    if (previous && previous.socket !== link.socket) {
      previous.socket.destroy();
    }
    const worker = {
      id,
      region,
      label,
      publicAddress,
      pingPort,
      endpoints,
      maxWorlds,
      version,
      worlds: 0,
      players: 0,
      connectedAt: this.clock(),
      heardAt: this.clock(),
      resume: randomBytes(16).toString("hex"),
      socket: link.socket,
    };
    link.worker = worker;
    this.workers.set(id, worker);
    this.send(link.socket, {
      t: "welcome",
      resume: worker.resume,
      resumed: Boolean(previous),
      rules: this.ext.rules,
      stunServers: [],
      paths: [],
    });
    this.log("extension-connected", { id, region, label, publicAddress, pingPort, builds: Object.keys(endpoints) });
    this.publishState();
  }

  async handleAsk(worker, to, line) {
    if (typeof line !== "string" || /[\r\n]/u.test(line)) throw Error("Invalid console command");
    if (to === "backend") {
      return this.backend(line);
    }
    if (to === "proxy") {
      const parts = line.trim().split(/\s+/u);
      const verb = parts[0];
      if (verb === "admit" && parts.length === 4) {
        return this.admitLinked(parts[1], parts[2], parts[3]);
      }
      if (verb === "matchmaking-token" && parts.length === 2) {
        return this.matchmakingToken(parts[1]);
      }
      return this.run(line);
    }
    throw Error("Unknown service");
  }

  /// Verifies a player's join ticket for an Official Extension VPS (mirrors `Proxy::admit_linked`).
  admitLinked(authentication, ticket, build) {
    const session = this.state.issuedTokens.get(authentication);
    if (!session || session.expires <= this.clock() || session.claims.appBuildId !== build) {
      throw Error("Invalid game-server session");
    }
    const opened = openTicket(this.settings.matchKey, ticket, build, authentication);
    const { claims } = session;
    if (!opened || opened.profile !== claims.profileId || opened.name !== claims.nameOnPlatform) {
      throw Error("Invalid join ticket");
    }
    const assignment = this.state.matches.get(claims.gameSessionId);
    const match = assignment?.expires > this.clock() ? assignment.match ?? null : null;
    const matchmakingToken = issueTicket(this.settings.matchKey, "mm", build, authentication);
    return {
      sessionId: claims.sid,
      gameSessionId: claims.gameSessionId,
      name: claims.nameOnPlatform,
      profile: claims.profileId,
      purpose: opened.purpose,
      match,
      matchmakingToken,
    };
  }

  matchmakingToken(gameSession) {
    for (const [token, session] of this.state.issuedTokens) {
      if (session.claims.gameSessionId === gameSession && session.expires > this.clock()) {
        return { matchmakingToken: issueTicket(this.settings.matchKey, "mm", session.claims.appBuildId, token) };
      }
    }
    throw Error("Your session has ended");
  }

  prune() {
    const now = this.clock();
    let changed = false;
    for (const [id, worker] of this.workers) {
      if (now - worker.heardAt > SILENT_MS) {
        this.log("extension-timed-out", { id, region: worker.region });
        worker.socket.destroy();
        this.workers.delete(id);
        changed = true;
      }
    }
    if (changed) this.publishState();
  }

  /// Returns candidate game servers (online workers + local main if dedicated is enabled) serving `build`.
  candidates(build, fallbackEndpoint) {
    const list = [];
    if (this.state.hosting?.dedicated !== false && fallbackEndpoint) {
      list.push({
        id: "local",
        region: this.localRegion,
        label: this.localLabel,
        endpoint: fallbackEndpoint,
        worlds: 0,
        maxWorlds: 256,
      });
    }
    for (const worker of this.workers.values()) {
      const port = worker.endpoints[build];
      if (!port) continue;
      if (worker.worlds >= worker.maxWorlds) continue;
      list.push({
        id: worker.id,
        region: worker.region,
        label: worker.label,
        endpoint: { address: worker.publicAddress, port, connectionType: 1 },
        worlds: worker.worlds,
        maxWorlds: worker.maxWorlds,
      });
    }
    return list;
  }

  /// Resolves a player's effective region label for matchmaking from their manual override or measured pings.
  effectiveRegion(claims) {
    const pref = typeof claims?.region === "string" ? claims.region.trim() : "";
    if (pref && pref.toLowerCase() !== "auto") {
      if (pref.toLowerCase() === "local" || pref.toLowerCase() === this.localRegion.toLowerCase()) {
        return this.localRegion;
      }
      for (const worker of this.workers.values()) {
        if (worker.id === pref.toLowerCase() || worker.region.toLowerCase() === pref.toLowerCase()) {
          return worker.region;
        }
      }
    }
    const pings = claims?.pings && typeof claims.pings === "object" ? claims.pings : null;
    if (pings) {
      let bestRegion = null;
      let bestPing = Infinity;
      const check = (id, region) => {
        const ms = Number(pings[id]);
        if (Number.isFinite(ms) && ms >= 0 && ms < bestPing) {
          bestPing = ms;
          bestRegion = region;
        }
      };
      if (this.state.hosting?.dedicated !== false) check("local", this.localRegion);
      for (const worker of this.workers.values()) check(worker.id, worker.region);
      if (bestRegion) return bestRegion;
    }
    return this.localRegion;
  }

  /// Lowest measured ping a player has to any online server in `region`, for spillover ranking.
  pingForRegion(pings, region) {
    if (!pings || typeof pings !== "object") return Infinity;
    let best = Infinity;
    const consider = (id, reg) => {
      if (reg.toLowerCase() !== String(region ?? "").toLowerCase()) return;
      const ms = Number(pings[id]);
      if (Number.isFinite(ms) && ms >= 0 && ms < best) best = ms;
    };
    consider("local", this.localRegion);
    for (const worker of this.workers.values()) consider(worker.id, worker.region);
    return best;
  }

  /// Picks the closest healthy game server for a player's menu / Practice world.
  endpointForPlayer(session, fallbackGameServer) {
    const fallback = typeof fallbackGameServer === "function" ? fallbackGameServer(session) : fallbackGameServer;
    const build = session?.claims?.appBuildId;
    if (!build) return fallback;
    const pool = this.candidates(build, fallback);
    if (!pool.length) return fallback;
    const pref = typeof session?.claims?.region === "string" ? session.claims.region.trim().toLowerCase() : "";
    if (pref && pref !== "auto") {
      const matched = pool
        .filter((c) => c.id === pref || c.region.toLowerCase() === pref)
        .sort((a, b) => (a.worlds / a.maxWorlds) - (b.worlds / b.maxWorlds))[0];
      if (matched) return matched.endpoint;
    }
    const pings = session?.claims?.pings && typeof session.claims.pings === "object" ? session.claims.pings : null;
    if (pings) {
      let best = null;
      let bestScore = Infinity;
      for (const cand of pool) {
        const ms = Number(pings[cand.id]);
        if (!Number.isFinite(ms) || ms < 0) continue;
        const loadPenalty = (cand.worlds / cand.maxWorlds) * 15;
        const score = ms + loadPenalty;
        if (score < bestScore) { bestScore = score; best = cand; }
      }
      if (best) return best.endpoint;
    }
    return fallback;
  }

  /// Picks the optimal extension VPS for a match lobby by minimizing average + worst-case player ping.
  chooseForLobby(members, build, fallbackEndpoint) {
    const pool = this.candidates(build, fallbackEndpoint);
    if (!pool.length) return { id: "local", region: this.localRegion, endpoint: fallbackEndpoint };
    // Honor a shared manual override if every member requested the same specific region/extension.
    const manual = members.map((m) => typeof m.manualRegion === "string" ? m.manualRegion.trim().toLowerCase() : "");
    if (manual.length > 0 && manual[0] && manual[0] !== "auto" && manual.every((r) => r === manual[0])) {
      const matched = pool
        .filter((c) => c.id === manual[0] || c.region.toLowerCase() === manual[0])
        .sort((a, b) => (a.worlds / a.maxWorlds) - (b.worlds / b.maxWorlds))[0];
      if (matched) return { id: matched.id, region: matched.region, endpoint: matched.endpoint };
    }
    let best = pool[0];
    let bestScore = Infinity;
    for (const cand of pool) {
      let sum = 0;
      let worst = 0;
      for (const member of members) {
        const raw = member.pings && typeof member.pings === "object" ? Number(member.pings[cand.id]) : NaN;
        const est = Number.isFinite(raw) && raw >= 0
          ? raw
          : member.region && member.region.toLowerCase() === cand.region.toLowerCase() ? 40 : 160;
        sum += est;
        if (est > worst) worst = est;
      }
      const avg = members.length ? sum / members.length : 0;
      const loadPenalty = (cand.worlds / cand.maxWorlds) * 20;
      const score = avg + 0.25 * worst + loadPenalty;
      if (score < bestScore) { bestScore = score; best = cand; }
    }
    return { id: best.id, region: best.region, endpoint: best.endpoint };
  }

  endpointById(extensionId, build, fallbackEndpoint) {
    if (!extensionId || extensionId === "local") return fallbackEndpoint;
    const worker = this.workers.get(extensionId);
    const port = worker?.endpoints?.[build];
    if (!worker || !port) return fallbackEndpoint;
    return { address: worker.publicAddress, port, connectionType: 1 };
  }

  publicRegions() {
    const regions = [];
    if (this.state.hosting?.dedicated !== false) {
      regions.push({
        id: "local",
        region: this.localRegion,
        label: this.localLabel,
        address: this.settings.publicAddress,
        pingPort: this.ext?.localPingPort ?? 443,
        online: true,
        local: true,
      });
    }
    for (const worker of this.workers.values()) {
      regions.push({
        id: worker.id,
        region: worker.region,
        label: worker.label,
        address: worker.publicAddress,
        pingPort: worker.pingPort,
        online: true,
        local: false,
      });
    }
    return regions;
  }

  publishState() {
    if (!this.ext) return;
    const payload = {
      localRegion: this.localRegion,
      localLabel: this.localLabel,
      regions: this.publicRegions(),
      updatedAt: this.clock(),
    };
    try {
      fs.mkdirSync(path.dirname(this.stateFile), { recursive: true });
      const tmp = `${this.stateFile}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify(payload, null, 2), "utf8");
      fs.renameSync(tmp, this.stateFile);
    } catch (error) {
      this.log("extension-state-write-failed", { message: error.message });
    }
  }

  snapshot() {
    return {
      enabled: true,
      port: this.port,
      localRegion: this.localRegion,
      localLabel: this.localLabel,
      spilloverSeconds: Math.round(this.spilloverMs / 1000),
      enforceVersion: this.ext?.enforceVersion !== false,
      requiredVersion: this.ext?.requiredVersion ?? null,
      workers: [...this.workers.values()].map((w) => ({
        id: w.id,
        region: w.region,
        label: w.label,
        publicAddress: w.publicAddress,
        pingPort: w.pingPort,
        builds: Object.keys(w.endpoints),
        worlds: w.worlds,
        maxWorlds: w.maxWorlds,
        players: w.players,
        version: w.version,
        connectedAt: w.connectedAt,
        heardAt: w.heardAt,
      })),
    };
  }

  async close() {
    if (this.timer) { clearInterval(this.timer); this.timer = null; }
    for (const socket of this.links) socket.destroy();
    this.links.clear();
    this.workers.clear();
    try { if (fs.existsSync(this.stateFile)) fs.unlinkSync(this.stateFile); } catch { /* ignore */ }
    if (this.server) {
      await new Promise((resolve) => this.server.close(resolve));
      this.server = null;
    }
  }
}

module.exports = { ExtensionHub };
