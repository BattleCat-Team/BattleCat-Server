"use strict";
// What the game server on a player's PC may ask of this server. It uses the same console lines as a game
// server next to these services, but only for the players it was given: its own, and those of a match it
// hosts. It never learns a real session ID or the ticket key; players are named by admission handles.
const net = require("node:net");
const { randomUUID } = require("node:crypto");
const { issueTicket, openTicket } = require("../tickets.cjs");

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u;
const TIMEOUT_MS = 5000;
const MAX_ANSWER = 1 << 20;
const MAX_ADMISSIONS = 64;

/// Backend console lines a peer may send: where the profile stands, whether a build follows it, and in which
/// worlds the line makes sense (the player's own menu and Practice, or a match hosted here).
const BACKEND = Object.freeze({
  player: { build: true, own: true, match: true },
  progression: { build: true, own: true, match: true },
  equip: { build: true, own: true },
  loadout: { build: true, own: true },
  "select-playlists": { build: true, own: true },
  "select-loadout": { build: true, own: true, match: true },
  "legacy-opt-in": { own: true },
  "prestige-start": { build: true, own: true },
  "prestige-unlock": { own: true },
  "activate-booster": { build: true, own: true },
  "use-boosters": { match: true },
  "match-complete": { match: true, limited: "result" },
  "match-left": { match: true, limited: "leave" },
  "grant-xp": { match: true, limited: "player" },
  "grant-weapon-xp": { match: true, limited: "weapons" },
  "grant-character-xp": { match: true, limited: "characters" },
});

/// One line to a loopback console and its answer.
function askConsole(address, line) {
  const separator = address.lastIndexOf(":");
  return new Promise((resolve, reject) => {
    const socket = net.connect(Number(address.slice(separator + 1)), address.slice(0, separator), () => socket.write(`${line}\n`));
    const chunks = [];
    let length = 0;
    const fail = message => { socket.destroy(); reject(Error(message)); };
    socket.setTimeout(TIMEOUT_MS, () => fail("The server did not answer"));
    socket.on("error", () => fail("The server is not available"));
    socket.on("close", () => reject(Error("The server closed the request")));
    socket.on("data", chunk => {
      chunks.push(chunk);
      length += chunk.length;
      if (length > MAX_ANSWER) return fail("The server's answer is too long");
      if (chunk.at(-1) !== 10) return;
      const answer = Buffer.concat(chunks).toString("utf8").trimEnd(), space = answer.indexOf(" ");
      socket.destroy();
      if (answer.slice(0, space) === "ok") resolve(JSON.parse(answer.slice(space + 1)));
      else reject(Error(answer.slice(space + 1)));
    });
  });
}

class Gateway {
  constructor({ state, settings, hosts, run, backend = line => askConsole(settings.backendConsole, line), log = () => {} }) {
    Object.assign(this, { state, settings, hosts, run, backend, log });
  }

  async ask(peer, to, line) {
    if (typeof line !== "string" || /[\r\n]/u.test(line)) throw Error("Invalid request");
    const [verb, ...args] = line.split(" ");
    if (to === "backend") return this.askBackend(peer, verb, args);
    if (to === "proxy") return this.askProxy(peer, verb, args);
    throw Error("Unknown service");
  }

  /// A player joining a world on this peer: both leases of the join, verified here.
  admit(peer, authentication, ticket, build) {
    const session = this.state.issuedTokens.get(authentication);
    if (!session || session.expires <= Date.now() || session.claims.appBuildId !== build || peer.build !== build)
      throw Error("Invalid game-server session");
    const opened = openTicket(this.settings.matchKey, ticket, build, authentication);
    const { claims } = session;
    if (!opened || opened.profile !== claims.profileId || opened.name !== claims.nameOnPlatform) throw Error("Invalid join ticket");
    const assignment = this.state.matches.get(claims.gameSessionId);
    const match = assignment?.expires > Date.now() ? assignment.match ?? null : null;
    const id = /^match-(.+)$/u.exec(opened.purpose)?.[1] ?? null;
    if (id) {
      const hosted = this.hosts.hostedBy(peer, id);
      if (!hosted || hosted.endedAt || match?.id !== id) throw Error("This match is not hosted here");
      // Each stay in a match earns its experience anew.
      hosted.finished.delete(claims.profileId);
      hosted.progress.delete(claims.profileId);
      this.hosts.account(hosted, claims.profileId).left = false;
    } else if (!["menu", "practice"].includes(opened.purpose) || claims.profileId !== peer.profile)
      throw Error("This world belongs to another player");
    for (const [handle, admission] of peer.admissions)
      if (admission.session.expires <= Date.now() || (admission.profile === claims.profileId && admission.match === id)) peer.admissions.delete(handle);
    if (peer.admissions.size >= MAX_ADMISSIONS) throw Error("Too many players");
    const handle = randomUUID();
    peer.admissions.set(handle, { session, authentication, profile: claims.profileId, build, match: id });
    return { sessionId: handle, gameSessionId: handle, name: claims.nameOnPlatform, profile: claims.profileId,
      purpose: opened.purpose, match, matchmakingToken: this.matchmakingToken(authentication, build) };
  }

  matchmakingToken(authentication, build) { return issueTicket(this.settings.matchKey, "mm", build, authentication); }

  admission(peer, handle) {
    const admission = peer.admissions.get(handle);
    if (!admission || admission.session.expires <= Date.now()) throw Error("Your session has ended");
    return admission;
  }

  /// The match hosted here that the player is in; null for the peer's own player outside one.
  place(peer, profile, rules) {
    if (!UUID.test(profile ?? "")) throw Error("Invalid profile");
    const hosted = rules.match && this.hosts.hostedFor(peer, profile);
    if (hosted) return hosted;
    if (rules.own && profile === peer.profile) return null;
    throw Error("This player is not in a world on this PC");
  }

  async askBackend(peer, verb, args) {
    if (verb === "session" && args.length === 3) {
      const admission = this.admission(peer, args[0]);
      if (admission.profile !== args[1] || admission.build !== args[2]) throw Error("Your session has ended");
      return this.backend(`session ${admission.session.claims.sid} ${args[1]} ${args[2]}`);
    }
    const rules = Object.hasOwn(BACKEND, verb) ? BACKEND[verb] : null;
    if (!rules || (rules.build && args[1] !== peer.build)) throw Error("Unsupported request");
    const hosted = this.place(peer, args[0], rules);
    if (verb === "activate-booster") {
      const queued = [...peer.admissions.values()].some(admission => admission.profile === peer.profile && !admission.match
        && admission.session.expires > Date.now()
        && this.state.matchmaking.members.get(admission.session.claims.gameSessionId)?.profile === peer.profile);
      if (!queued) throw Error("XP boosters can only be activated while queueing");
    }
    if (verb === "use-boosters") {
      const [profile, participation, weaponMs, factionMs] = args;
      const match = hosted.id.replaceAll("-", "").toUpperCase();
      if (!participation?.startsWith(`${match}-`)) throw Error("Invalid booster usage for this match");
      const account = this.hosts.account(hosted, profile);
      account.boosterUsage ??= new Map();
      if (account.boosterUsage.has(participation)) return {};
      if (account.boosterUsage.size >= MAX_ADMISSIONS) throw Error("Too many booster usage reports");
      const elapsed = Math.max(0, Date.now() - account.joinedAt);
      const reported = [Number(weaponMs), Number(factionMs)];
      if (reported.some(value => !Number.isSafeInteger(value) || value < 0)) throw Error("Invalid booster usage");
      const used = [0, 0];
      for (const previous of account.boosterUsage.values()) {
        used[0] += previous[0];
        used[1] += previous[1];
      }
      const accepted = reported.map((value, kind) => Math.min(value, Math.max(0, elapsed - used[kind])));
      account.boosterUsage.set(participation, accepted);
      try {
        return await this.backend(`${verb} ${profile} ${participation} ${accepted.join(" ")}`);
      } catch (error) {
        account.boosterUsage.delete(participation);
        throw error;
      }
    }
    if (!rules.limited) return this.backend([verb, ...args].join(" "));
    return this.earn(hosted, verb, rules.limited, args);
  }

  async earn(hosted, verb, kind, [profile, ...rest]) {
    const { guard } = this.hosts, account = this.hosts.account(hosted, profile);
    if (account.recorded || (kind === "leave" && account.left)) throw Error("The match is already recorded");
    let line;
    if (kind === "result" || kind === "leave") {
      const payload = JSON.parse(rest.join(" "));
      account[kind === "result" ? "recorded" : "left"] = true;
      line = `${verb} ${profile} ${JSON.stringify(kind === "result" ? guard.result(account, profile, payload) : guard.leave(account, payload))}`;
    } else {
      const amount = kind === "player" ? guard.player(account, profile, rest[0])
        : /^[0-9A-F]{32}$/u.test(rest[0]) ? guard.item(account, kind, rest[0], rest[1]) : 0;
      if (!amount) return {};
      line = `${verb} ${profile} ${kind === "player" ? "" : `${rest[0]} `}${amount}`;
    }
    // Recorded now, so the host's last progress report no longer counts. A leave carries no experience.
    if (kind !== "leave") hosted.finished.add(profile);
    return this.backend(line);
  }

  askProxy(peer, verb, args) {
    if (verb === "admit" && args.length === 3) return this.admit(peer, ...args);
    if (verb === "playlist-menu" && args.length === 1 && args[0] === peer.build) return this.run(`playlist-menu ${args[0]}`);
    if (verb === "matchmaking-token" && args.length === 1) {
      const admission = this.admission(peer, args[0]);
      return { matchmakingToken: this.matchmakingToken(admission.authentication, admission.build) };
    }
    if (verb === "lobby-vote" && args.length === 4) {
      const admission = this.admission(peer, args[0]);
      if (admission.profile !== peer.profile) throw Error("This player is not in a world on this PC");
      return this.state.matchmaking.vote(admission.session.claims.gameSessionId, args[1], args[2], Number(args[3]));
    }
    if (verb === "booster-queue" && args.length === 2) {
      const admission = this.admission(peer, args[0]);
      if (admission.profile !== peer.profile || args[1] !== peer.profile || admission.match)
        throw Error("This player is not in the host's queue");
      return this.run(`booster-queue ${admission.session.claims.gameSessionId} ${args[1]}`);
    }
    if (verb === "match-report" && args.length === 3) {
      const admission = this.admission(peer, args[0]);
      if (admission.match !== args[1] || !this.hosts.hostedBy(peer, args[1])) throw Error("This match is not hosted here");
      if (args[2] === "left") peer.admissions.delete(args[0]);
      return this.run(`match-report ${admission.session.claims.gameSessionId} ${args[1]} ${args[2]}`);
    }
    if (verb === "match-joinable" && args.length === 2 && this.hosts.hostedBy(peer, args[0]))
      return this.run(`match-joinable ${args[0]} ${args[1]}`);
    if (["menu", "menu-departed"].includes(verb) && args.length === 1) {
      this.place(peer, args[0], { own: true, match: true });
      return this.run(`${verb} ${args[0]}`);
    }
    if (verb === "menu-recover" && args.length === 1) {
      this.place(peer, args[0], { own: true });
      return this.run(`menu-recover ${args[0]}`);
    }
    if (verb === "menu-party" && args.length === 2) {
      const admission = this.admission(peer, args[0]);
      if (admission.profile !== args[1]) throw Error("This player is not in a world on this PC");
      return this.run(`menu-party ${admission.session.claims.gameSessionId} ${args[1]}`);
    }
    throw Error("Unsupported request");
  }

  /// Streams the player's lobby to their own menu; returns the function that ends it.
  watch(peer, handle, callback) {
    const admission = this.admission(peer, handle);
    if (admission.profile !== peer.profile) throw Error("This player is not in a world on this PC");
    return this.state.matchmaking.watch(admission.session.claims.gameSessionId, callback);
  }
}

module.exports = { Gateway, askConsole };
