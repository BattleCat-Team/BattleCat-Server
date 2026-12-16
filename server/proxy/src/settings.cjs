"use strict";
// Proxy settings from the environment (server/config.cjs provides them), validated once.
const path = require("node:path");
const { ticketKey } = require("./tickets.cjs");
const {
  DEFAULT_GAME_SERVER,
  gameServerEndpoint,
  gameServerForSession,
  parseGameServerEndpoints,
} = require("./services/group.cjs");

const SERVER_DIRECTORY = path.resolve(__dirname, "../..");

function integer(env, name, fallback, minimum, maximum) {
  const text = env[name] ?? String(fallback);
  const value = Number(text);
  if (!/^\d+$/u.test(text) || value < minimum || value > maximum)
    throw Error(`${name} must be an integer from ${minimum} to ${maximum}`);
  return value;
}

function botsEnabled(text) {
  const setting = text.toLowerCase();
  if (!["off", "weak", "medium", "strong", "random"].includes(setting)) throw Error("XD_MATCH_BOTS must be Off, Weak, Medium, Strong or Random");
  return setting !== "off";
}

function loadSettings(env = process.env) {
  const port = (name, fallback) => integer(env, name, fallback, 1, 65535);
  const proxyPort = port("XD_PROXY_PORT", 11005);
  if (proxyPort === 65535) throw Error("XD_PROXY_PORT must leave room for its ping port");
  const connectionType = integer(env, "XD_GAMESERVER_CONNECTION", DEFAULT_GAME_SERVER.connectionType, 0, 2);
  const fallbackGameServer = {
    address: env.XD_GAMESERVER_ADDRESS || DEFAULT_GAME_SERVER.address,
    port: port("XD_GAMESERVER_PORT", DEFAULT_GAME_SERVER.port),
    connectionType,
  };
  gameServerEndpoint(fallbackGameServer);
  const authMode = env.AUTH_MODE || "open";
  if (!["open", "accounts", "discord"].includes(authMode)) throw Error("AUTH_MODE must be 'open', 'accounts' or 'discord'");
  return Object.freeze({
    listenAddress: env.XD_LISTEN_ADDRESS || "127.0.0.1",
    publicAddress: env.XD_PUBLIC_ADDRESS || "127.0.0.1",
    keyStorePort: port("XD_KEY_STORE_PORT", 11000),
    proxyListPort: port("XD_PROXY_LIST_PORT", 11001),
    proxyPort,
    pingPort: proxyPort + 1,
    proxyId: integer(env, "XD_PROXY_ID", 1, 0, 0xffffffff),
    maxConnections: integer(env, "XD_PROXY_MAX_CONNECTIONS", 256, 8, 10000),
    /// Wait for the startup group channels before assigning (see services/group.cjs).
    groupTokenDelayMs: integer(env, "XD_GROUP_TOKEN_RESPONSE_DELAY_MS", 0, 0, 5000),
    // A Practice assignment lives as long as the Practice world it names.
    practiceSessionMs: integer(env, "XD_GAMESERVER_PRACTICE_SESSION_MINUTES", 60, 1, 1440) * 60000,
    votingMs: integer(env, "XD_MATCH_VOTING_SECONDS", 25, 5, 120) * 1000,
    postVoteWaitMs: integer(env, "XD_MATCH_POST_VOTE_WAIT_SECONDS", 30, 2, 120) * 1000,
    lobbyMs: integer(env, "XD_MATCH_LOBBY_MINUTES", 15, 1, 1440) * 60000,
    /// The game server fills open match slots with bots (XD_MATCH_BOTS other than Off).
    bots: botsEnabled(env.XD_MATCH_BOTS ?? "off"),
    matchKey: ticketKey(env.XD_MATCHMAKING_KEY),
    gameServer: gameServerForSession(parseGameServerEndpoints(env.XD_GAMESERVER_ENDPOINTS, connectionType),
      fallbackGameServer),
    authMode,
    authDirectory: path.resolve(SERVER_DIRECTORY, "backend", env.AUTH_DATA_DIRECTORY || "data"),
    certDirectory: path.resolve(env.XD_CERT_DIR || path.join(SERVER_DIRECTORY, "certs")),
    /// Records each connection's decrypted bytes to <port>-<id>.bin (diagnostics only).
    capture: env.XD_PROXY_CAPTURE === "1",
    consoleAddress: env.XD_PROXY_CONSOLE || null,
  });
}

module.exports = { loadSettings, SERVER_DIRECTORY };
