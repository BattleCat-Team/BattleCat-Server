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
const { regionProxyId } = require("./proxy-list.cjs");
const { recoverMenu } = require("./services/group.cjs");
const { XpGuard } = require("./p2p/xp-guard.cjs");
const { ExtensionAlerts, discordPost } = require("./extension-alerts.cjs");

const PROTOCOL = 1;
const MAX_LINE = 1 << 20;
const MAX_UNSENT = 8 << 20;
const HELLO_MS = 10_000;
/// A worker reports every second. One that stays silent this long gets no new players and has to prove it is alive.
const SILENT_MS = 3000;
const PROBE_MS = 2000;
/// Failed probes in a row that make a worker lost. The game drops a dead connection after 5 seconds.
const PROBE_FAILURES = 2;
/// A worker that still runs its worlds may take this long to reconnect; its players' match leases outlast it.
const RECONNECT_MS = 40_000;
/// Pause for new players after a loss, doubled with each further loss within an hour (capped at 60 s so
/// transient hub outages/DDoS waves do not lock out healthy workers for long).
const PAUSE_MS = 15_000, MAX_PAUSE_MS = 60_000, LOSS_MEMORY_MS = 3_600_000;
/// Half of the players with bad connections for this long means the VPS itself is throttled or overloaded.
const STRAIN_MS = 10_000, STRAIN_PAUSE_MS = 300_000, STRAIN_PLAYERS = 3;
/// Players join within seconds of being sent to a worker.
const JOIN_MS = 20_000, MISSED_JOINS = 3;
const TICK_MS = 1000;
/// Workers send their scoreboards and sessions for this long after the panel asked for them.
const WATCHED_MS = 5000;
const CONSOLE_TIMEOUT_MS = 5000;
const MAX_CONSOLE_ANSWER = 1 << 20;
const ID_PATTERN = /^[a-z0-9][a-z0-9._-]{0,31}$/iu;
/// The commands a game server needs (gameserver/src/backend.rs and proxy.rs). The consoles also delete, ban and
/// reward players, which a leaked worker secret must not reach.
const WORKER_COMMANDS = {
  backend: new Set(["session", "player", "activate-booster", "use-boosters", "equip", "loadout", "legacy-opt-in",
    "select-loadout", "select-playlists", "progression", "match-complete", "match-left", "anticheat-report", "grant-xp",
    "grant-weapon-xp", "grant-character-xp", "prestige-start", "prestige-unlock"]),
  proxy: new Set(["admit", "matchmaking-token", "menu", "menu-departed", "menu-recover", "menu-party", "booster-queue",
    "lobby-vote", "match-report", "match-joinable", "playlist-menu"]),
};
const EARNINGS = { "match-complete": "result", "grant-xp": "player", "grant-weapon-xp": "weapons", "grant-character-xp": "characters" };
const PROFILE_FIRST = new Set(["menu", "menu-departed", "menu-recover"]);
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

/// Whether the worker program still answers: its ping port closes every connection it accepts. A connection alone
/// proves nothing, because the system accepts it even while the program hangs.
function probe({ publicAddress, pingPort }) {
  return new Promise((resolve) => {
    const socket = net.connect(pingPort, publicAddress);
    const finish = (alive) => { socket.destroy(); resolve(alive); };
    const timer = setTimeout(() => finish(false), PROBE_MS);
    socket.on("close", () => clearTimeout(timer));
    socket.on("end", () => finish(true));
    socket.on("error", () => finish(false));
    socket.resume();
  });
}

class ExtensionHub {
  constructor({ settings, state, run, backend = (line) => askConsole(settings.backendConsole, line), log = () => {}, clock = Date.now,
    alive = probe, post = discordPost(settings.extensions?.webhook, log) }) {
    this.settings = settings;
    this.ext = settings.extensions;
    this.state = state;
    this.run = run;
    this.backend = backend;
    this.log = log;
    this.clock = clock;
    this.alive = alive;
    this.guard = new XpGuard({ limits: settings.extensions?.xpLimits, clock });
    this.alerts = new ExtensionAlerts({ post, clock });
    this.workers = new Map();
    /// Per worker ID, also while it is away: recent losses, the end of its pause and whether it is drained.
    this.standing = new Map();
    this.published = null;
    this.links = new Set();
    this.stateFile = path.join(settings.authDirectory, "extensions.json");
    this.server = null;
    this.timer = null;
    this.watchedAt = -Infinity;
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
    this.timer = setInterval(() => this.tick(), TICK_MS).unref();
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
      const { worker } = link;
      if (worker?.socket !== socket || this.workers.get(worker.id) !== worker) return;
      this.log("extension-disconnected", { id: worker.id, region: worker.region });
      if (worker.quitting) this.lose(worker, "it was stopped");
      else this.suspect(worker);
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
    if (worker.socket !== link.socket) return;
    worker.heardAt = this.clock();
    if (worker.missingAt !== null) {
      worker.missingAt = null;
      this.publishState();
    }
    if (message.t === "ping") {
      this.measure(worker, message);
      if (Number.isInteger(message.worlds) && message.worlds >= 0) worker.worlds = message.worlds;
      if (Number.isInteger(message.players) && message.players >= 0) worker.players = message.players;
      worker.scoreboards = Array.isArray(message.scoreboards) ? message.scoreboards : [];
      worker.sessions = Array.isArray(message.sessions) ? message.sessions : [];
      this.send(link.socket, { t: "pong", at: message.at, watched: this.clock() - this.watchedAt < WATCHED_MS });
      return;
    }
    if (message.t === "progress") {
      if (this.runsOn(worker, message.match) && message.players && typeof message.players === "object")
        for (const [profile, earned] of Object.entries(message.players)) {
          const admission = this.admission(worker, profile);
          if (admission?.stay?.match === message.match && !admission.stay.recorded) admission.stay.earned = earned;
        }
      return;
    }
    if (message.t === "quit") {
      worker.quitting = true;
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
      // A worker reconnecting after a brief hub drop may still send watches for players whose
      // admissions were cleared; ignore them instead of tearing down the worker link in a loop.
      if (!worker.admissions.has(handle)) return;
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
    const refuse = (reason, wantedVersion) => {
      this.send(link.socket, { t: "refused", reason, wantedVersion });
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
      this.alerts.away(id, `it runs version ${version || "unknown"} instead of ${this.ext.requiredVersion}, so its automatic update did not work`);
      return refuse(`Version mismatch: worker ${version || "unknown"} does not match required ${this.ext.requiredVersion}`, this.ext.requiredVersion);
    }
    const run = String(hello.run ?? "");
    if (!/^[0-9a-f]{32}$/u.test(run)) return refuse("Invalid extension run ID");
    const previous = this.workers.get(id);
    const resumed = previous?.run === run;
    if (previous && !resumed) this.lose(previous, "it restarted");
    const worker = resumed ? previous : {
      run,
      admissions: new Map(),
      missed: new Set(),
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
      scoreboards: [],
      sessions: [],
      connectedAt: this.clock(),
      heardAt: this.clock(),
      resume: randomBytes(16).toString("hex"),
      missingAt: null,
      failures: 0,
      probing: false,
      strainedAt: null,
      quitting: false,
      socket: null,
    };
    const replaced = worker.socket;
    Object.assign(worker, { socket: link.socket, heardAt: this.clock(), missingAt: null, failures: 0 });
    replaced?.destroy();
    link.worker = worker;
    this.workers.set(id, worker);
    this.alerts.back(id);
    this.send(link.socket, {
      t: "welcome",
      resume: worker.resume,
      resumed,
      rules: this.ext.rules,
      stunServers: [],
      paths: [],
    });
    this.log("extension-connected", { id, region, label, publicAddress, pingPort, builds: Object.keys(endpoints) });
    this.publishState();
  }

  async handleAsk(worker, to, line) {
    if (typeof line !== "string" || /[\r\n]/u.test(line)) throw Error("Invalid console command");
    if (!Object.hasOwn(WORKER_COMMANDS, to)) throw Error("Unknown service");
    if (!WORKER_COMMANDS[to].has(line.trim().split(/\s+/u)[0])) throw Error("Extension workers may not use this command");
    const parts = line.trim().split(/\s+/u);
    const verb = parts[0];
    if (to === "backend") return this.askBackend(worker, verb, parts.slice(1), line);
    if (verb === "admit" && parts.length === 4) {
      return this.admitLinked(parts[1], parts[2], parts[3], worker);
    }
    const here = verb === "playlist-menu" || (verb === "match-joinable" ? this.runsOn(worker, parts[1])
      : PROFILE_FIRST.has(verb) ? this.admission(worker, parts[1]) : worker.admissions.has(parts[1]));
    if (!here) throw Error("This player is not on this server");
    if (verb === "matchmaking-token" && parts.length === 2) {
      return this.matchmakingToken(parts[1]);
    }
    return this.run(line);
  }

  /// The newest stay of a player on a worker. Others may have access to the VPS, so it only acts for players sent there.
  admission(worker, profile) {
    return [...worker.admissions.values()].findLast((admission) => admission.profile === profile);
  }

  runsOn(worker, match) { return this.state.allocations?.running.get(match)?.extensionId === worker.id; }

  /// Runs a backend line for a player on this worker, with the experience limited to what play can earn.
  askBackend(worker, verb, args, line) {
    const profile = args[verb === "session" ? 1 : 0];
    const admission = this.admission(worker, profile);
    if (!admission) throw Error("This player is not on this server");
    const kind = EARNINGS[verb];
    const { stay } = admission;
    if (stay && verb === "match-left") stay.recorded = true;
    if (!kind) return this.backend(line);
    if (!stay) throw Error("This player is not in a match on this server");
    if (stay.resulted) throw Error("The match is already recorded");
    const { guard } = this, { account } = stay;
    // What the match itself saves replaces its last progress report.
    stay.recorded = true;
    if (kind === "result") {
      stay.resulted = true;
      const result = guard.result(account, profile, JSON.parse(line.slice(line.indexOf("{"))));
      return this.backend(`${verb} ${profile} ${JSON.stringify(result)}`);
    }
    const amount = kind === "player" ? guard.player(account, profile, args[1])
      : /^[0-9A-F]{32}$/u.test(args[1]) ? guard.item(account, kind, args[1], args[2]) : 0;
    if (!amount) return {};
    return this.backend(`${verb} ${profile} ${kind === "player" ? "" : `${args[1]} `}${amount}`);
  }

  /// Verifies a player's join ticket for an Official Extension VPS (mirrors `Proxy::admit_linked`).
  admitLinked(authentication, ticket, build, worker) {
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
    const id = /^match-(.+)$/u.exec(opened.purpose)?.[1] ?? null;
    if (id && (match?.id !== id || !this.runsOn(worker, id))) throw Error("This match is not on this server");
    for (const [game, admission] of worker.admissions) if (admission.expires <= this.clock()) worker.admissions.delete(game);
    // The results of a match may still be on their way when its player is back in the menu.
    const stay = id ? { match: id, account: this.guard.account(), earned: null, recorded: false, resulted: false }
      : worker.admissions.get(claims.gameSessionId)?.stay ?? null;
    worker.admissions.delete(claims.gameSessionId);
    worker.admissions.set(claims.gameSessionId, { profile: claims.profileId, expires: session.expires, stay });
    session.joinedVisit = session.menuReturns ?? 0;
    worker.missed.clear();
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

  tick() {
    const now = this.clock();
    for (const worker of [...this.workers.values()]) {
      if (worker.missingAt === null && now - worker.heardAt > SILENT_MS) this.suspect(worker);
      else if (worker.missingAt !== null && now - worker.missingAt > RECONNECT_MS) this.lose(worker, "it did not reconnect");
      else if (worker.missingAt !== null) this.check(worker);
      if (this.workers.get(worker.id) === worker && worker.missingAt === null) this.checkJoins(worker);
    }
    this.alerts.tick();
    this.publishState();
  }

  /// Without a word from the worker, only its ping port tells a broken link from a dead server.
  suspect(worker) {
    if (worker.missingAt === null) {
      worker.missingAt = this.clock();
      worker.failures = 0;
      this.log("extension-missing", { id: worker.id, region: worker.region });
      this.publishState();
    }
    this.check(worker);
  }

  check(worker) {
    if (worker.probing) return;
    worker.probing = true;
    this.alive(worker).then((alive) => {
      worker.probing = false;
      if (this.workers.get(worker.id) !== worker || worker.missingAt === null) return;
      worker.failures = alive ? 0 : worker.failures + 1;
      if (worker.failures >= PROBE_FAILURES) this.lose(worker, "it does not answer");
    });
  }

  /// Gives up on a worker: its players keep what they earned and return to a menu on another server.
  lose(worker, reason) {
    this.workers.delete(worker.id);
    this.alerts.away(worker.id, reason);
    worker.socket.destroy();
    if (!worker.quitting) this.pauseAfterLoss(worker);
    for (const { profile, stay } of worker.admissions.values()) {
      if (!stay?.earned || stay.recorded) continue;
      const { grants } = this.guard.progress(stay.account, profile, stay.earned);
      (async () => { for (const line of grants) await this.backend(line); })()
        .catch((error) => this.log("extension-progress-failed", { profile, message: error.message }));
    }
    let returned = 0;
    for (const record of [...this.state.allocations?.running.values() ?? []])
      if (record.extensionId === worker.id) returned += this.state.allocations.abandon(record.id);
    for (const session of this.menuSessions(worker)) returned += this.returnToMenu(session);
    this.log("extension-lost", { id: worker.id, region: worker.region, reason, returned });
    this.publishState();
  }

  pauseAfterLoss({ id }) {
    const now = this.clock(), standing = this.standingOf(id);
    standing.losses = [...standing.losses.filter((at) => now - at < LOSS_MEMORY_MS), now];
    this.pause(id, Math.min(PAUSE_MS * 2 ** (standing.losses.length - 1), MAX_PAUSE_MS));
  }

  pause(id, ms) {
    const standing = this.standingOf(id);
    standing.pausedUntil = Math.max(standing.pausedUntil, this.clock() + ms);
  }

  standingOf(id) {
    if (!this.standing.has(id)) this.standing.set(id, { losses: [], pausedUntil: 0, drained: false });
    return this.standing.get(id);
  }

  drain(name, drained) {
    const id = name.toLowerCase();
    if (!this.workers.has(id) && !this.standing.has(id)) throw Error("Unknown extension server");
    this.standingOf(id).drained = drained;
    this.log("extension-drain", { id, drained });
    this.publishState();
    return { id, drained };
  }

  unpause(name) {
    const id = name.toLowerCase();
    if (!this.workers.has(id) && !this.standing.has(id)) throw Error("Unknown extension server");
    const standing = this.standingOf(id);
    standing.pausedUntil = 0;
    standing.losses = [];
    this.log("extension-unpaused", { id });
    this.publishState();
    return { id, pausedUntil: 0 };
  }

  maxPlayersFor(id) {
    const override = this.standing.get(id)?.maxPlayers;
    return override !== undefined ? override : (this.ext?.maxPlayers ?? 0);
  }

  setMaxPlayers(name, maxPlayers) {
    const id = name.toLowerCase();
    if (!this.workers.has(id) && !this.standing.has(id)) throw Error("Unknown extension server");
    if (!Number.isInteger(maxPlayers) || maxPlayers < 0 || maxPlayers > 100_000) throw Error("Max players must be 0..100000");
    this.standingOf(id).maxPlayers = maxPlayers;
    this.log("extension-max-players", { id, maxPlayers });
    return { id, maxPlayers };
  }

  /// Why a worker gets no new players, or "ready".
  status(worker) {
    const standing = this.standingOf(worker.id);
    if (worker.missingAt !== null) return "missing";
    if (standing.drained) return "draining";
    if (standing.pausedUntil > this.clock()) return "paused";
    return "ready";
  }

  accepts(id) {
    if (id === "local") return true;
    const worker = this.workers.get(id);
    return Boolean(worker) && this.status(worker) === "ready";
  }

  available() { return [...this.workers.values()].filter((worker) => this.status(worker) === "ready"); }

  /// `measured` players sent enough to judge their connection, `strained` of them have a bad one.
  measure(worker, { measured, strained }) {
    const now = this.clock();
    if (!(measured >= STRAIN_PLAYERS && strained * 2 >= measured)) { worker.strainedAt = null; return; }
    worker.strainedAt ??= now;
    if (now - worker.strainedAt < STRAIN_MS) return;
    if (this.status(worker) === "ready") this.log("extension-strained", { id: worker.id, region: worker.region, measured, strained });
    this.pause(worker.id, STRAIN_PAUSE_MS);
  }

  /// Players whose menu runs on this worker and who have no match.
  menuSessions(worker) {
    const sessions = new Set([...this.state.groupChannels].map((channel) => channel.groupSession));
    return [...sessions].filter((session) => session?.menuWorker === worker.id && session.expires > this.clock() &&
      !(this.state.matches.get(session.claims.gameSessionId)?.expires > this.clock()));
  }

  returnToMenu(session) {
    try {
      recoverMenu(session.claims.profileId, { matchKey: this.settings.matchKey, matches: this.state.matches,
        groupChannels: this.state.groupChannels, gameServer: (other) => this.endpointForPlayer(other, this.settings.gameServer), playerParty: this.state.matchmaking?.playerParty });
      return 1;
    } catch (error) {
      this.log("extension-return-failed", { profile: session.claims.profileId, message: error.message });
      return 0;
    }
  }

  /// A player who was sent to this worker but never arrived plays elsewhere from now on.
  checkJoins(worker) {
    const now = this.clock();
    for (const session of this.menuSessions(worker)) {
      const visit = session.menuReturns ?? 0;
      if (!session.menuTokenSeq || session.joinedVisit === visit) continue;
      if (session.visit?.number !== visit || session.visit.worker !== worker.id) { session.visit = { number: visit, worker: worker.id, at: now }; continue; }
      if (now - session.visit.at < JOIN_MS) continue;
      session.unreachable = (session.unreachable ?? new Set()).add(worker.id);
      worker.missed.add(session.claims.profileId);
      this.log("extension-join-missed", { id: worker.id, profile: session.claims.profileId });
      // Only evict a worker when nobody is playing on it; otherwise individual blocked/VPN players
      // get moved elsewhere via returnToMenu without kicking active matches on a reachable node.
      if (worker.players === 0 && worker.missed.size >= MISSED_JOINS) {
        this.lose(worker, "players cannot join it");
        return;
      }
      this.returnToMenu(session);
    }
  }

  /// Returns candidate game servers (online workers + local main if dedicated is enabled) serving `build`.
  candidates(build, fallbackEndpoint, seats = 1) {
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
    for (const worker of this.available()) {
      const port = worker.endpoints[build];
      if (!port) continue;
      if (worker.worlds >= worker.maxWorlds) continue;
      const maxPlayers = this.maxPlayersFor(worker.id);
      if (maxPlayers > 0 && worker.players + seats > maxPlayers) continue;
      list.push({
        id: worker.id,
        region: worker.region,
        label: worker.label,
        endpoint: { address: worker.publicAddress, port, connectionType: 1, worker: worker.id, proxyId: regionProxyId(worker.region) },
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
      for (const worker of this.available()) {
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
      for (const worker of this.available()) check(worker.id, worker.region);
      if (bestRegion) return bestRegion;
    }
    return this.localRegion;
  }

  /// Lowest measured ping a player has to any online server in `region`, for ranking the other regions.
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
    const pool = this.candidates(build, fallback).filter((c) => !session.unreachable?.has(c.id));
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
  /// Stays in `region` if one is given, unless no server there can take the match.
  chooseForLobby(members, build, fallbackEndpoint, region = null) {
    const everywhere = this.candidates(build, fallbackEndpoint, Math.max(1, members.length)).filter((c) => this.canReach(members, c.id));
    const regional = region ? everywhere.filter((c) => c.region.toLowerCase() === region.toLowerCase()) : [];
    const pool = regional.length ? regional : everywhere;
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

  canReach(members, id) {
    return !members.some((member) => this.state.issuedTokens.get(member.authentication)?.unreachable?.has(id));
  }

  endpointById(extensionId, build, fallbackEndpoint) {
    if (!extensionId || extensionId === "local") return fallbackEndpoint;
    const worker = this.workers.get(extensionId);
    const port = worker?.endpoints?.[build];
    if (!worker || !port) return fallbackEndpoint;
    return { address: worker.publicAddress, port, connectionType: 1, proxyId: regionProxyId(worker.region) };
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
    for (const worker of this.available()) {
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
    const regions = this.publicRegions(), published = JSON.stringify(regions);
    if (published === this.published) return;
    const payload = { localRegion: this.localRegion, localLabel: this.localLabel, regions, updatedAt: this.clock() };
    try {
      fs.mkdirSync(path.dirname(this.stateFile), { recursive: true });
      const tmp = `${this.stateFile}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify(payload, null, 2), "utf8");
      fs.renameSync(tmp, this.stateFile);
      this.published = published;
    } catch (error) {
      this.log("extension-state-write-failed", { message: error.message });
    }
  }

  /// The live scoreboards of the matches on workers; the first answer after a while is empty.
  scoreboards() {
    this.watchedAt = this.clock();
    return [...this.workers.values()].flatMap((worker) => worker.scoreboards.filter((board) => this.runsOn(worker, board?.match)));
  }

  /// Who is on which worker and in what world; the first answer after a while is empty.
  sessions() {
    this.watchedAt = this.clock();
    return [...this.workers.values()].flatMap((worker) => worker.sessions
      .filter((session) => this.admission(worker, session?.player?.profile))
      .map((session) => ({ profile: session.player.profile, world: String(session.world), server: worker.label })));
  }

  snapshot() {
    return {
      enabled: true,
      port: this.port,
      localRegion: this.localRegion,
      localLabel: this.localLabel,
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
        maxPlayers: this.maxPlayersFor(w.id),
        version: w.version,
        status: this.status(w),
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
