"use strict";
// Loopback menu console: replies are `ok <json>` or `error <message>`.
const net = require("node:net");
const { returnToMenu, recoverMenu } = require("./services/group.cjs");
const { issueTicket, openTicket } = require("./tickets.cjs");

const HTTP_REQUEST = /^[A-Z]+ \S+ HTTP\/\d/u;

const HELP = [
  "help",
  "extensions: lists connected official extension VPS workers and their live load",
  "extension-sessions: the players on extension VPS workers and their worlds",
  "extension-scoreboards: the live scoreboard of every match on extension VPS workers",
  "extension-drain <id> <on|off>: sends no new players or matches to an extension VPS, before maintenance or its end",
  "extension-limit <id> <0..100000>: sets a live player cap for an extension VPS (0 = unlimited)",
  "extension-unpause <id>: clears a temporary loss/strain pause on an extension VPS immediately",
  "debug-match <build> <mode> <map> <profile,...>: authenticated direct debug match",
  "matches: lists match catalogs and waiting lobbies",
  "playlist-menu <appBuildId>: returns enabled native menu definitions",
  "playlist-save <json>: validates and saves one host playlist in server.ini",
  "match-create <appBuildId> <mode> <map> <capacity>: prepares a waiting lobby",
  "match-plan <lobby> <mode> <map> <capacity>: changes a waiting lobby's plan",
  "match-voting <lobby>: starts the map ballot with the current players",
  "match-winner <lobby> [candidate]: finishes voting, optionally overriding the result",
  "match-start <lobby> [force]: allocates the selected map; force permits a solo host test",
  "match-stop <match>: returns its players to the menu",
  "match-cancel <lobby>: ends a waiting lobby and cancels its players' searches",
  "matchmaking-lock [true|false]: pauses or resumes new matchmaking searches (cancels waiting lobbies)",
  "chat-log <profile>: the player's chat messages of the last 48 hours, newest last",
  "menu <profile>: sends the player from their Practice world back to the menu",
  "menu-recover <profile>: re-assigns the menu after a stuck 0% menu load",
  "menu-party <gameSession> <profile>: returns the admitted party leader and their match teammates to the menu",
  "admit <authentication> <profile> <appBuildId>: verifies a game-server join and returns its backend session",
];
const MAX_LINE = 1024;
const limit = line => line.startsWith("playlist-save ") ? 65536 : MAX_LINE;

/// Runs one console line; starting a match answers once its host is chosen.
function createCommands({ state, settings, log }) {
  return function run(line) {
    if (line.startsWith("playlist-save ")) {
      const { build, ...input } = JSON.parse(line.slice(14));
      const result = state.playlists.save(build, input);
      log("console-playlist-save", { build, key: result.key, revision: result.revision });
      return result;
    }
    const [verb, ...args] = line.trim().split(/\s+/u);
    if (verb === "debug-match" && args.length === 4)
      return require("./debug-match.cjs").debugMatch(state, args[0], args[1], args[2], args[3].split(","));
    if (verb === "booster-queue" && args.length === 2) {
      const member = state.matchmaking.members.get(args[0]);
      if (member?.profile !== args[1]) throw Error("XP boosters can only be activated while queueing");
      return {};
    }
    if (verb === "help" && !args.length) return HELP;
    if (verb === "chat-log" && args.length === 1) return state.chatLog.read(args[0]);
    if (verb === "extensions" && !args.length) {
      return state.extensions ? state.extensions.snapshot() : { enabled: false, workers: [] };
    }
    if (verb === "extension-sessions" && !args.length) return state.extensions?.sessions() ?? [];
    if (verb === "extension-scoreboards" && !args.length) return state.extensions?.scoreboards() ?? [];
    if (verb === "extension-drain" && args.length === 2 && ["on", "off"].includes(args[1])) {
      if (!state.extensions) throw Error("Extension servers are not enabled");
      return state.extensions.drain(args[0], args[1] === "on");
    }
    if (verb === "extension-limit" && args.length === 2 && /^\d+$/u.test(args[1])) {
      if (!state.extensions) throw Error("Extension servers are not enabled");
      return state.extensions.setMaxPlayers(args[0], Number(args[1]));
    }
    if (verb === "extension-unpause" && args.length === 1) {
      if (!state.extensions) throw Error("Extension servers are not enabled");
      return state.extensions.unpause(args[0]);
    }
    if (verb === "hosting-modes" && (args.length === 0 || args.length === 2)) {
      if (!state.hosting) throw Error("Hosting mode control not available");
      if (!args.length) return { ...state.hosting };
      const parseBool = (v, label) => {
        if (v === "true" || v === "1") return true;
        if (v === "false" || v === "0") return false;
        throw Error(`${label} must be true or false`);
      };
      const dedicated = parseBool(args[0], "dedicated");
      const p2p = parseBool(args[1], "p2p");
      if (!dedicated && !p2p) throw Error("At least one hosting mode (dedicated or p2p) must stay enabled");
      if (dedicated && !state.hosting.dedicatedAvailable) throw Error("Restart required to start dedicated game server");
      if (p2p && !state.hosting.p2pAvailable) throw Error("Restart required to start P2P hub");
      state.hosting.dedicated = dedicated;
      state.hosting.p2p = p2p;
      log("console-hosting-modes", { dedicated, p2p });
      return { ...state.hosting };
    }
    if (verb === "matchmaking-lock" && args.length <= 1) {
      if (!args.length) return { locked: Boolean(state.matchmaking.locked) };
      if (!["true", "false", "1", "0"].includes(args[0]))
        throw Error("locked must be true or false");
      const result = state.matchmaking.setLocked(args[0] === "true" || args[0] === "1");
      log("console-matchmaking-lock", result);
      return result;
    }
    if (verb === "matchmaking-settings" && (args.length === 0 || args.length === 3)) {
      if (!args.length) {
        return {
          votingSeconds: Math.round((state.matchmaking.votingMs ?? 25000) / 1000),
          playerWaitSeconds: Math.round((state.matchmaking.playerWaitMs ?? 30000) / 1000),
          bots: Boolean(state.matchmaking.bots),
          locked: Boolean(state.matchmaking.locked),
        };
      }
      const votingSec = Number(args[0]);
      const playerWaitSec = Number(args[1]);
      if (!Number.isSafeInteger(votingSec) || votingSec < 5 || votingSec > 120)
        throw Error("votingSeconds must be 5 to 120");
      if (!Number.isSafeInteger(playerWaitSec) || playerWaitSec < 0 || playerWaitSec > 120)
        throw Error("playerWaitSeconds must be 0 to 120");
      if (!["true", "false", "1", "0"].includes(args[2]))
        throw Error("bots must be true or false");
      const bots = args[2] === "true" || args[2] === "1";
      state.matchmaking.votingMs = votingSec * 1000;
      state.matchmaking.playerWaitMs = playerWaitSec * 1000;
      state.matchmaking.bots = bots;
      log("console-matchmaking-settings", { votingSeconds: votingSec, playerWaitSeconds: playerWaitSec, bots });
      return { votingSeconds: votingSec, playerWaitSeconds: playerWaitSec, bots, locked: Boolean(state.matchmaking.locked) };
    }
    if (verb === "matches" && !args.length) {
      const snapshot = state.matchmaking.snapshot();
      if (state.allocations) {
        snapshot.running = state.allocations.snapshot();
        if (state.hub) snapshot.peers = state.hub.snapshot();
        for (const lobby of snapshot.lobbies) lobby.startError = state.matchmaking.lobbies.get(lobby.id).startError ??
          state.allocations.reason(state.matchmaking.lobbies.get(lobby.id), true) ??
          state.allocations.hosts?.reason(state.matchmaking.lobbies.get(lobby.id));
      }
      return snapshot;
    }
    if (verb === "playlist-menu" && args.length === 1) return state.playlists.menu(args[0]);
    if (verb === "match-create" && args.length === 4) {
      const lobby = state.matchmaking.create(args[0], args[1], args[2], Number(args[3]));
      log("console-match-create", { lobby: lobby.id });
      return state.matchmaking.view(lobby);
    }
    if (verb === "match-plan" && args.length === 4) {
      const result = state.matchmaking.edit(args[0], args[1], args[2], Number(args[3]));
      log("console-match-plan", result);
      return result;
    }
    if (verb === "match-voting" && args.length === 1) return state.matchmaking.startVoting(args[0]);
    if (verb === "match-winner" && (args.length === 1 || args.length === 2))
      return state.matchmaking.finishVoting(args[0], args.length === 2 ? Number(args[1]) : undefined);
    if (verb === "match-start" && (args.length === 1 || (args.length === 2 && args[1] === "force")))
      return state.allocations.startHosted(args[0], args.length === 2);
    if (verb === "match-report" && args.length === 3) return state.allocations.report(args[0], args[1], args[2]);
    if (verb === "match-joinable" && args.length === 2 && ["0", "1", "true", "false"].includes(args[1]))
      return state.allocations.reportJoinable(args[0], args[1] === "1" || args[1] === "true");
    if (verb === "match-stop" && args.length === 1) return state.allocations.stop(args[0]);
    if (verb === "lobby-vote" && args.length === 4)
      return state.matchmaking.vote(args[0], args[1], args[2], Number(args[3]));
    if (verb === "match-cancel" && args.length === 1) {
      const result = state.matchmaking.cancel(args[0]);
      log("console-match-cancel", result);
      return result;
    }
    if (verb === "nodes" && !args.length) {
      return state.regionalNodes ? state.regionalNodes.snapshot() : [];
    }
    if (verb === "match-region" && args.length === 2) {
      const lobby = state.matchmaking.lobbies.get(args[0]);
      if (!lobby) throw Error("Unknown waiting lobby");
      lobby.region = args[1] === "-" ? "" : args[1];
      return { lobby: lobby.id, region: lobby.region };
    }
    if (verb === "matchmaking-token" && args.length === 1) {
      for (const [authentication, session] of state.issuedTokens) {
        if (session.expires > Date.now() && session.claims.gameSessionId === args[0]) {
          return { matchmakingToken: issueTicket(settings.matchKey, "mm", session.claims.appBuildId, authentication) };
        }
      }
      throw Error("Unknown game session");
    }
    if (verb === "admit" && args.length === 3) {
      const session = state.issuedTokens.get(args[0]);
      if (!session || session.expires <= Date.now() || session.claims.appBuildId !== args[2])
        throw Error("Invalid game-server session");
      const assignment = state.matches?.get(session.claims.gameSessionId);
      const match = assignment?.expires > Date.now() ? assignment.match ?? null : null;
      if (session.claims.profileId === args[1]) {
        return { sessionId: session.claims.sid, gameSessionId: session.claims.gameSessionId, name: session.claims.nameOnPlatform, match };
      }
      // Remote regional gameservers without matchKey send the signed join ticket for Central verification.
      const opened = args[1].includes(".") ? openTicket(settings.matchKey, args[1], args[2], args[0]) : null;
      if (!opened || opened.profile !== session.claims.profileId || opened.name !== session.claims.nameOnPlatform)
        throw Error("Invalid game-server session");
      return {
        sessionId: session.claims.sid,
        gameSessionId: session.claims.gameSessionId,
        name: session.claims.nameOnPlatform,
        profile: session.claims.profileId,
        purpose: opened.purpose,
        match,
        matchmakingToken: issueTicket(settings.matchKey, "mm", args[2], args[0]),
      };
    }
    if (verb === "menu-recover" && args.length === 1) {
      const result = recoverMenu(args[0], { matchKey: settings.matchKey, matches: state.matches,
        groupChannels: state.groupChannels, gameServer: settings.gameServer, playerParty: state.matchmaking?.playerParty,
        delayMs: settings.menuReturnDelayMs });
      log("console-menu-recover", { profile: args[0], ...result });
      return result;
    }
    if ((["menu", "menu-departed"].includes(verb) && args.length === 1) || (verb === "menu-party" && args.length === 2)) {
      const profile = args.at(-1);
      if (verb === "menu-party" && state.matches.get(args[0])?.profile !== profile)
        throw Error("No active assignment for this player");
      const party = verb === "menu-party" ? state.allocations.returnParty(args[0]) : null;
      const result = party ?? returnToMenu(profile, { matchKey: settings.matchKey, matches: state.matches,
        groupChannels: state.groupChannels, gameServer: settings.gameServer, playerParty: state.matchmaking?.playerParty,
        delayMs: verb === "menu-departed" ? settings.menuReturnDelayMs : 0 });
      log("console-menu", { profile, ...result });
      return result;
    }
    throw Error(`unknown command ${JSON.stringify(line.trim())}; see help`);
  };
}

function createConsole({ address, state, settings, log }) {
  const separator = address.lastIndexOf(":");
  const host = address.slice(0, separator).replace(/^\[(::1)\]$/u, "$1"), port = Number(address.slice(separator + 1));
  if (!["127.0.0.1", "::1"].includes(host) || !Number.isInteger(port) || port < 1 || port > 65535)
    throw Error("XD_PROXY_CONSOLE must be a loopback host:port");
  const run = createCommands({ state, settings, log });

  const server = net.createServer((socket) => {
    let buffer = "", unwatch = null, answers = Promise.resolve();
    socket.on("close", () => unwatch?.());
    socket.setEncoding("utf8");
    socket.on("error", () => socket.destroy());
    socket.on("data", (chunk) => {
      buffer += chunk;
      for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
        const line = buffer.slice(0, end);
        if (Buffer.byteLength(line) > limit(line)) { socket.destroy(); return; }
        // A web page can reach loopback ports; its HTTP request must not run the body's lines as commands.
        if (HTTP_REQUEST.test(line)) { socket.destroy(); return; }
        buffer = buffer.slice(end + 1);
        if (line.startsWith("lobby-watch ")) {
          try {
            const args = line.split(" ");
            if (args.length !== 2 || !args[1] || unwatch) throw Error("Invalid lobby watcher");
            unwatch = state.matchmaking.watch(args[1], value => {
              if (!socket.write(`ok ${JSON.stringify(value)}\n`)) socket.destroy();
            });
          } catch (error) { socket.end(`error ${error.message}\n`); }
          return;
        }
        if (unwatch) { socket.destroy(); return; }
        const result = (async () => run(line))();
        // Answers keep the order of their commands.
        answers = answers.then(() => result).then(value => `ok ${JSON.stringify(value)}\n`, error => `error ${error.message}\n`)
          .then(answer => { if (!socket.destroyed) socket.write(answer); });
        result.catch(() => {});
      }
      if (Buffer.byteLength(buffer) > limit(buffer)) socket.destroy();
    });
  });
  return { server, host, port };
}

module.exports = { createConsole, createCommands };
