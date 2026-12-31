"use strict";
// PoW/TLS key store, proxy list, channel multiplexer and ping services.
const path = require("node:path");
const { createGameAuthority } = require("../../backend/src/auth/game-authority.cjs");
const { loadSettings, SERVER_DIRECTORY } = require("./settings.cjs");
const { createLog, createCapture } = require("./log.cjs");
const { createChatLog } = require("./chat-log.cjs");
const { createSecureContext, listen } = require("./pow-tls.cjs");
const { proxyList } = require("./proxy-list.cjs");
const { serveMain, servePing } = require("./multiplexer.cjs");
const { createConsole, createCommands } = require("./console.cjs");
const { Hub } = require("./p2p/hub.cjs");
const { ExtensionHub } = require("./extensions.cjs");
const { Matchmaking } = require("./matchmaking.cjs");
const { MatchAllocations } = require("./match-allocation.cjs");
const { Playlists } = require("./playlists.cjs");
const { Chat } = require("./services/chat.cjs");
const { createBotCommands } = require("./services/bot-commands.cjs");
const { askConsole } = require("./p2p/gateway.cjs");
const { playerHandoff } = require("./services/group.cjs");
const { refreshProfilePresence } = require("./services/profile-cache.cjs");

let settings = loadSettings();
const log = createLog(path.resolve(process.argv[2] || path.join(SERVER_DIRECTORY, "logs", "proxy")));
const chatLog = createChatLog(log.directory);
const authority = createGameAuthority(settings.authDirectory);
// Session tokens outlive the login connection; services on later connections use them.
const state = { issuedTokens: new Map(), matches: new Map(), groupChannels: new Set(),
  profileChannels: new Set(), groupData: new Map() };
state.chat = new Chat({ issuedTokens: state.issuedTokens, matches: state.matches, logChat: chatLog,
  changeBots: settings.botCommandConsole && createBotCommands(line => askConsole(settings.botCommandConsole, line)) });
state.playlists = new Playlists(path.join(SERVER_DIRECTORY, "server.ini"), path.join(settings.authDirectory, "synced-playlists.ini"));
state.hosting = {
  dedicated: settings.dedicated,
  p2p: Boolean(settings.p2p),
  dedicatedAvailable: settings.dedicated,
  p2pAvailable: Boolean(settings.p2p),
};
const isP2pSession = claims => Boolean(state.hosting.p2p && (!state.hosting.dedicated || claims?.p2p));
state.extensions = settings.extensions
  ? new ExtensionHub({ settings, state, run: line => createCommands({ state, settings, log })(line), log })
  : null;
state.matchmaking = new Matchmaking({ limit: settings.maxConnections, lobbyMs: settings.lobbyMs,
  votingMs: settings.votingMs, playerWaitMs: settings.playerWaitMs, departure: { settleMs: settings.groupTokenDelayMs, timeoutMs: 5000 }, bots: settings.bots, playlists: state.playlists, readParty: authority.party,
  playerParty: authority.playerParty, rating: authority.rating, isP2p: isP2pSession, extensions: state.extensions,
  findFollower: (profile, build) => playerHandoff(state.groupChannels, profile, build),
  canQueue(token, gameSession) {
    const login = state.issuedTokens.get(token);
    return login?.claims.gameSessionId === gameSession && login.expires > Date.now() &&
      !(state.matches.get(gameSession)?.expires > Date.now());
  } });
const dedicatedGameServer = settings.gameServer;
const resolveDedicated = session => state.extensions
  ? state.extensions.endpointForPlayer(session, dedicatedGameServer)
  : dedicatedGameServer(session);
if (settings.p2p) {
  // Pure P2P routes everyone to their local host; hybrid mode enforces the signed JWT p2p claim strictly.
  state.hub = new Hub({ settings, state, authority, log, run: line => createCommands({ state, settings, log })(line) });
  settings = Object.freeze({
    ...settings,
    gameServer: session => {
      if (isP2pSession(session.claims)) {
        return state.hub.menuServer(session);
      }
      return resolveDedicated(session);
    },
  });
} else if (state.extensions) {
  settings = Object.freeze({ ...settings, gameServer: resolveDedicated });
}
state.allocations = new MatchAllocations({ hosts: state.hub?.hosts, extensions: state.extensions, hosting: state.hosting, matchmaking: state.matchmaking, matches: state.matches,
  issuedTokens: state.issuedTokens, key: settings.matchKey, gameServer: resolveDedicated, matchServer: dedicatedGameServer, groupChannels: state.groupChannels });
const lobbyTimer = setInterval(() => {
  try { state.matchmaking.prune(); state.allocations.tick(); }
  catch (error) { log("lobby-tick-error", { message: error?.message }); }
}, 1000).unref();
const presenceTimer = setInterval(() => {
  try { refreshProfilePresence(state.profileChannels, state.groupData); }
  catch (error) { log("presence-tick-error", { message: error?.message }); }
}, 10000).unref();
const secureContext = createSecureContext(settings.certDirectory);
let sequence = 0;

const roles = [
  [settings.keyStorePort, () => {}],
  [settings.proxyListPort, (socket, context) => {
    const list = proxyList(settings);
    socket.write(list);
    log("list-sent", { port: context.port, id: context.id, bytes: list.length });
  }],
  [settings.proxyPort, serveMain],
  [settings.pingPort, servePing],
];

const servers = roles.map(([port, serve]) => listen({
  port,
  host: settings.listenAddress,
  secureContext,
  // Isolate each port's socket table so ping/list bursts on 11006/11001 cannot lock out players on 11005.
  connections: new Set(),
  maxConnections: settings.maxConnections,
  log,
  onSecure(socket) {
    const id = ++sequence;
    let bytes = 0;
    const capture = settings.capture ? createCapture(log.directory, port, id) : null;
    log("connected", { port, id, remoteAddress: socket.remoteAddress, remotePort: socket.remotePort, protocol: socket.getProtocol?.() });
    socket.on("data", (chunk) => {
      bytes += chunk.length;
      if (capture) {
        capture.write(chunk);
        log("data", { port, id, length: chunk.length, total: bytes });
      }
    });
    socket.on("close", () => {
      capture?.close();
      log("closed", { port, id, bytes });
    });
    serve(socket, { settings, authority, state, log, port, id });
  },
}));

const proxyConsole = settings.consoleAddress ? createConsole({ address: settings.consoleAddress, state, settings, log }) : null;
proxyConsole?.server.on("error", error => log("console-error", { message: error?.message }));
proxyConsole?.server.listen(proxyConsole.port, proxyConsole.host, () =>
  log("console-started", { host: proxyConsole.host, port: proxyConsole.port }));

state.hub?.listen().catch(error => {
  console.error(`The match service cannot start: ${error.message}`);
  process.exit(1);
});
state.extensions?.listen().catch(error => {
  console.error(`The extension hub cannot start: ${error.message}`);
  process.exit(1);
});

let stopping = false;
async function stop() {
  if (stopping) return;
  stopping = true;
  clearInterval(lobbyTimer);
  clearInterval(presenceTimer);
  for (const socket of connections) socket.destroy();
  await state.hub?.close();
  await state.extensions?.close();
  await Promise.all([...servers, ...(proxyConsole ? [proxyConsole.server] : [])]
    .map((server) => new Promise((resolve) => server.close(resolve))));
  authority.close();
  await chatLog.close();
  await log.close();
}
process.on("SIGINT", stop);
process.on("SIGTERM", stop);
