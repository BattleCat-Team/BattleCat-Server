"use strict";
// Proxy settings from the environment (server/config.cjs provides them), validated once.
const path = require("node:path");
const { ticketKey } = require("./tickets.cjs");
const { RULES } = require("./p2p/hub.cjs");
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

/// What a player can earn on servers outside this machine.
function xpLimits(env) {
  const limit = (name, fallback) => integer(env, name, fallback, 0, 5_000_000);
  return { maxXpPerMinute: limit("XD_MAX_XP_PER_MINUTE", 1500), maxMatchXp: limit("XD_MAX_MATCH_XP", 25000),
    maxWeaponXpPerMatch: limit("XD_MAX_WEAPON_XP_PER_MATCH", 15000), maxHourlyXp: limit("XD_MAX_HOURLY_XP", 60000),
    minMatchSeconds: limit("XD_MIN_MATCH_SECONDS", 30) };
}

/// Player-hosted matches (src/p2p); null runs every world on the configured game server instead.
function peerSettings(env, port) {
  if (!env.XD_PEER_PORT) return null;
  return Object.freeze({
    port: port("XD_PEER_PORT"),
    relay: env.XD_PEER_RELAY !== "false",
    maxRelayed: integer(env, "XD_PEER_MAX_RELAYED", 32, 0, 10000),
    relayKbit: integer(env, "XD_PEER_RELAY_KBIT", 1500, 64, 100000),
    stunServers: (env.XD_PEER_STUN_SERVERS ?? "").split(",").filter(Boolean),
    bindLogins: env.XD_PEER_BIND_LOGINS !== "false",
    tlsCert: env.TLS_CERT,
    tlsKey: env.TLS_KEY,
    rules: Object.fromEntries(RULES.filter(name => env[name]).map(name => [name, env[name]])),
    xpLimits: xpLimits(env),
  });
}

function extensionSettings(env, port) {
  if (env.XD_EXTENSIONS_ENABLED !== "true" && env.XD_EXTENSIONS_ENABLED !== "1") return null;
  const secret = String(env.XD_EXTENSIONS_SECRET ?? "").trim();
  if (secret.length < 16) throw Error("XD_EXTENSIONS_SECRET must be at least 16 characters when XD_EXTENSIONS_ENABLED=true");
  return Object.freeze({
    port: port("XD_EXTENSIONS_PORT", 11009),
    secret,
    localRegion: String(env.XD_EXTENSIONS_LOCAL_REGION || "EU").trim().slice(0, 32) || "EU",
    localLabel: String(env.XD_EXTENSIONS_LOCAL_LABEL || "EU (Main)").trim().slice(0, 64) || "EU (Main)",
    localPingPort: port("PORT", 443),
    xpLimits: xpLimits(env),
    maxPlayers: integer(env, "XD_EXTENSIONS_MAX_PLAYERS", 0, 0, 100_000),
    enforceVersion: env.XD_EXTENSIONS_ENFORCE_VERSION !== "false",
    /// Workers run the version of this server; a build without one accepts any.
    requiredVersion: String(env.XD_EXTENSIONS_REQUIRED_VERSION || env.BATTLECAT_VERSION || "").trim() || null,
    webhook: env.XD_EXTENSIONS_WEBHOOK || null,
    tlsCert: env.TLS_CERT,
    tlsKey: env.TLS_KEY,
    rules: Object.fromEntries(RULES.filter(name => env[name]).map(name => [name, env[name]])),
  });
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
    maxConnections: integer(env, "XD_PROXY_MAX_CONNECTIONS", 2048, 8, 10000),
    /// Hold the group play token in BC_WaitForModeStage so level_frontend streaming completes
    /// before BC_SwitchGameServerStage requests the next world load (see services/group.cjs).
    groupTokenDelayMs: integer(env, "XD_GROUP_TOKEN_RESPONSE_DELAY_MS", 0, 0, 20000),
    /// Post-match return settle delay before pushing the menu play token (unloading a gameplay map
    /// takes longer than initial boot or leaving the menu).
    menuReturnDelayMs: integer(env, "XD_MENU_RETURN_DELAY_MS", env.XD_GROUP_TOKEN_RESPONSE_DELAY_MS ?? 0, 0, 20000),
    // A Practice assignment lives as long as the Practice world it names.
    practiceSessionMs: integer(env, "XD_GAMESERVER_PRACTICE_SESSION_MINUTES", 60, 1, 1440) * 60000,
    votingMs: integer(env, "XD_MATCH_VOTING_SECONDS", 25, 5, 120) * 1000,
    // XD_MATCH_POST_VOTE_WAIT_SECONDS is its name from when the wait followed the vote.
    playerWaitMs: integer(env, "XD_MATCH_PLAYER_WAIT_SECONDS", env.XD_MATCH_POST_VOTE_WAIT_SECONDS ?? 30, 2, 120) * 1000,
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
    backendConsole: env.XD_BACKEND_CONSOLE || null,
    /// Where `!bots` in the match chat goes; null turns the command off.
    botCommandConsole: env.XD_BOT_COMMANDS === "true" ? env.XD_GAMESERVER_ADMIN || null : null,
    dedicated: env.XD_DEDICATED_ENABLED !== "false",
    p2p: peerSettings(env, port),
    extensions: extensionSettings(env, port),
  });
}

module.exports = { loadSettings, SERVER_DIRECTORY };
