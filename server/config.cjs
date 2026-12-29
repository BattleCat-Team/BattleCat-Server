const path = require("node:path");
const fs = require("node:fs");
const net = require("node:net");
const { BUILDS, DATA_DIRECTORY, parseAllowedBuilds } = require("./backend/src/build-policy.cjs");
const { servedBuilds } = require("./data-packs.cjs");
const { CATEGORIES, parseUnlocks } = require("./backend/src/store-items.cjs");

function loadServerConfig(directory = __dirname, environment = process.env) {
  const filename = path.join(directory, "server.ini");
  const values = Object.create(null);
  const unlockValues = Object.create(null);
  const developerValues = Object.create(null);
  const federationValues = Object.create(null);
  const extensionValues = Object.create(null);
  const discordValues = Object.create(null);
  const p2pValues = Object.create(null);
  let section = "";
  if (fs.existsSync(filename)) {
    for (const raw of fs.readFileSync(filename, "utf8").split(/\r?\n/)) {
      const line = raw.trim();
      if (/^\[.*\]$/.test(line)) section = line.slice(1, -1).trim().toLowerCase();
      if (!line || /^[;#\[]/.test(line)) continue;
      const equal = line.indexOf("=");
      if (equal < 1) throw new Error("Invalid setting in server.ini");
      const key = line.slice(0, equal).trim(), setting = line.slice(equal + 1).trim();
      if (section.startsWith("playlist ")) continue;
      if (section === "unlocks") unlockValues[key] = setting;
      else if (section === "developer") developerValues[key.toLowerCase()] = setting;
      else if (section === "federation") federationValues[key.toLowerCase()] = setting;
      else if (section === "extensions") extensionValues[key.toLowerCase()] = setting;
      else if (section === "discord") discordValues[key.toLowerCase()] = setting;
      else if (section === "peertopeer") p2pValues[key.toLowerCase()] = setting;
      else values[key.toLowerCase()] = setting;
    }
  }
  const value = (name, env, fallback) => environment[env] ?? values[name.toLowerCase()] ?? fallback;
  const port = (name, env, fallback) => {
    const text = String(value(name, env, fallback));
    const number = Number(text);
    if (!/^\d+$/.test(text) || number < 1 || number > 65535) throw new Error(`${name} must be a port from 1 to 65535`);
    return number;
  };
  const whole = (name, env, fallback, min, max) => {
    const text = String(value(name, env, fallback));
    const number = Number(text);
    if (!/^\d+$/.test(text) || number < min || number > max) throw new Error(`${name} must be a whole number from ${min} to ${max}`);
    return number;
  };
  const flag = (name, env, fallback) => {
    const setting = String(value(name, env, fallback)).toLowerCase();
    if (!["true", "false", "1", "0"].includes(setting)) throw new Error(`${name} must be true or false`);
    return setting === "true" || setting === "1";
  };
  const mode = value("Mode", "AUTH_MODE", "open");
  if (!["open", "accounts", "discord"].includes(mode)) throw new Error("Mode must be 'open', 'accounts' or 'discord'");
  const listenAddress = value("ListenAddress", "XD_LISTEN_ADDRESS", "127.0.0.1");
  const publicAddress = value("PublicAddress", "XD_PUBLIC_ADDRESS", "127.0.0.1");
  if (!net.isIPv4(listenAddress)) throw new Error("ListenAddress must be an IPv4 bind address");
  for (const address of [listenAddress, publicAddress]) {
    if (!/^[A-Za-z0-9][A-Za-z0-9.-]{0,252}$/.test(address)) throw new Error("Use an IPv4 address or hostname in server.ini");
  }
  if (["0.0.0.0", "::"].includes(publicAddress)) throw new Error("PublicAddress must be an address players can reach");
  const backendPort = port("BackendPort", "PORT", 443);
  const configuredUrl = value("PublicBackendURL", "PUBLIC_BACKEND_URL", "");
  const publicBackendUrl = configuredUrl || (publicAddress === "127.0.0.1" ? "" :
    `https://${publicAddress}${backendPort === 443 ? "" : `:${backendPort}`}`);
  if (publicBackendUrl) {
    const parsed = new URL(publicBackendUrl);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password || parsed.pathname !== "/" || parsed.search || parsed.hash)
      throw new Error("PublicBackendURL must be an HTTPS origin without a path or credentials");
  }
  const maxConnections = Number(value("MaxConnections", "XD_PROXY_MAX_CONNECTIONS", 256));
  if (!Number.isSafeInteger(maxConnections) || maxConnections < 8 || maxConnections > 10000)
    throw new Error("MaxConnections must be an integer from 8 to 10000");
  const rawMaxPlayers = String(value("MaxPlayers", "XD_MAX_PLAYERS", "-1")).trim().toLowerCase();
  const maxPlayers = rawMaxPlayers === "unlimited" || rawMaxPlayers === "off" ? -1 : Number(rawMaxPlayers);
  if (!Number.isSafeInteger(maxPlayers) || maxPlayers < -1 || maxPlayers > 10000)
    throw new Error("MaxPlayers must be -1 (unlimited), 0 (maintenance), or 1 to 10000");
  const proxyPort = port("ProxyPort", "XD_PROXY_PORT", 11005);
  if (proxyPort === 65535) throw new Error("ProxyPort must leave room for its ping port");
  const allowedBuilds = parseAllowedBuilds(value("AllowedBuilds", "XD_ALLOWED_BUILDS", "all"));
  const loadoutChange = String(value("LoadoutChange", "XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "Immediate")).toLowerCase();
  if (!["immediate", "respawn"].includes(loadoutChange)) throw new Error("LoadoutChange must be 'Immediate' or 'Respawn'");
  const zombieHorde = String(value("ZombieHorde", "XD_GAMESERVER_PRACTICE_ZOMBIE_HORDE", "RabbidHunt")).toLowerCase();
  if (!["off", "rabbidhunt", "ready"].includes(zombieHorde)) throw new Error("ZombieHorde must be 'Off', 'RabbidHunt' or 'Ready'");
  const hitChecks = String(value("HitChecks", "XD_GAMESERVER_HIT_CHECKS", "Block")).toLowerCase();
  if (!["block", "log"].includes(hitChecks)) throw new Error("HitChecks must be 'Block' or 'Log'");
  const noclipLock = String(value("NoclipLock", "XD_GAMESERVER_NOCLIP_LOCK", "Log")).toLowerCase();
  if (!["block", "log"].includes(noclipLock)) throw new Error("NoclipLock must be 'Block' or 'Log'");
  const antiCheat = Object.freeze({ hitChecks, noclipLock });
  // Each build's listener: <Name>Port in server.ini, otherwise the profile's default port.
  const gamePorts = Object.freeze(Object.fromEntries(BUILDS.map(build => [build.name,
    port(build.name[0].toUpperCase() + build.name.slice(1) + "Port", `XD_GAMESERVER_${build.name.toUpperCase()}_PORT`, build.defaultPort)])));
  const practice = Object.freeze({
    sessionMinutes: whole("SessionMinutes", "XD_GAMESERVER_PRACTICE_SESSION_MINUTES", 60, 1, 1440),
    loadoutChange,
    playersPerWorld: whole("PlayersPerWorld", "XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD", 1, 1, 64),
    zombieHorde,
    abilityBots: flag("AbilityBots", "XD_GAMESERVER_PRACTICE_ABILITY_BOTS", true),
  });
  const worlds = Object.freeze({
    maxWorlds: whole("MaxWorlds", "XD_GAMESERVER_MAX_WORLDS", 256, 1, 100_000),
    tickRate: whole("TickRate", "XD_GAMESERVER_TICK_RATE", 30, 1, 128),
  });
  const votingSeconds = whole("VotingSeconds", "XD_MATCH_VOTING_SECONDS", 25, 5, 120);
  // The second names are from when this wait followed the vote.
  const playerWaitSeconds = whole("PlayerWaitSeconds", "XD_MATCH_PLAYER_WAIT_SECONDS",
    value("PostVoteWaitSeconds", "XD_MATCH_POST_VOTE_WAIT_SECONDS", 30), 2, 120);
  const lobbyMinutes = whole("LobbyMinutes", "XD_MATCH_LOBBY_MINUTES", 15, 1, 1440);
  const bots = String(value("Bots", "XD_MATCH_BOTS", "Random")).toLowerCase();
  if (!["off", "weak", "medium", "strong", "random"].includes(bots)) throw new Error("Bots must be 'Off', 'Weak', 'Medium', 'Strong' or 'Random'");
  const botXpText = String(value("BotXpMultiplier", "XD_MATCH_BOT_XP_MULTIPLIER", "0.25"));
  const botXpMultiplier = Number(botXpText);
  if (!/^\d+(?:\.\d+)?$/.test(botXpText) || !Number.isFinite(botXpMultiplier) || botXpMultiplier < 0 || botXpMultiplier > 1)
    throw new Error("BotXpMultiplier must be a number from 0.0 to 1.0");
  const collisionImprovements = flag("CollisionImprovements", "XD_COLLISION_IMPROVEMENTS", true);
  const lagCompensation = flag("LagCompensation", "XD_LAG_COMPENSATION", true);
  const network = Object.freeze({
    datagramMovement: flag("DatagramMovement", "XD_DATAGRAM_MOVEMENT", false),
    datagramInput: flag("DatagramInput", "XD_DATAGRAM_INPUT", false),
    compactFormat: flag("CompactFormat", "XD_COMPACT_FORMAT", false),
    positionRounding: flag("PositionRounding", "XD_POSITION_ROUNDING", false),
  });
  // [Unlocks] <Category>=true gives every player that category's store items; the rest stay locked.
  const unlocked = [];
  for (const [name, setting] of Object.entries(unlockValues)) {
    const category = CATEGORIES.find(known => known.toLowerCase() === name.toLowerCase());
    if (!category) throw new Error(`[Unlocks] ${name} is not a store item category: ${CATEGORIES.join(", ")}`);
    if (!/^(true|false)$/i.test(setting)) throw new Error(`[Unlocks] ${name} must be true or false`);
    if (setting.toLowerCase() === "true") unlocked.push(category);
  }
  const unlocks = parseUnlocks(environment.XD_UNLOCKS ?? unlocked.join(","));
  // [Developer] switches content the game files hold but never released; each is off by default.
  const developerSwitches = { unreleasedstoreitems: ["UnreleasedStoreItems", "XD_UNRELEASED_STORE_ITEMS"] };
  for (const key of Object.keys(developerValues))
    if (!developerSwitches[key]) throw new Error(`[Developer] ${key} is unknown: ${Object.values(developerSwitches).map(([name]) => name).join(", ")}`);
  const developerSwitch = (key) => {
    const [name, env] = developerSwitches[key];
    const setting = String(environment[env] ?? developerValues[key] ?? "false");
    if (!/^(true|false)$/i.test(setting)) throw new Error(`[Developer] ${name} must be true or false`);
    return setting.toLowerCase() === "true";
  };
  const developer = Object.freeze({ unreleasedStoreItems: developerSwitch("unreleasedstoreitems") });
  const fedValue = (name, env, fallback) => environment[env] ?? federationValues[name.toLowerCase()] ?? fallback;
  const fedFlag = (name, env, fallback) => {
    const setting = String(fedValue(name, env, fallback)).toLowerCase();
    if (!["true", "false", "1", "0"].includes(setting)) throw new Error(`[Federation] ${name} must be true or false`);
    return setting === "true" || setting === "1";
  };
  const fedWhole = (name, env, fallback, min, max) => {
    const text = String(fedValue(name, env, fallback));
    const number = Number(text);
    if (!/^\d+$/.test(text) || number < min || number > max) throw new Error(`[Federation] ${name} must be a whole number from ${min} to ${max}`);
    return number;
  };
  const federationRole = String(fedValue("Role", "XD_FEDERATION_ROLE", "standalone")).toLowerCase();
  if (!["standalone", "central", "node"].includes(federationRole))
    throw new Error("[Federation] Role must be 'standalone', 'central' or 'node'");
  const centralUrl = String(fedValue("CentralURL", "XD_CENTRAL_URL", "")).trim();
  if (centralUrl) {
    const parsed = URL.canParse(centralUrl) ? new URL(centralUrl) : null;
    if (!parsed || !["https:", "http:"].includes(parsed.protocol) || parsed.username || parsed.password)
      throw new Error("[Federation] CentralURL must be an HTTP(S) URL without credentials");
  }
  const nodeKey = String(fedValue("NodeKey", "XD_NODE_KEY", "")).trim();
  if (federationRole === "node" && (!centralUrl || !nodeKey))
    throw new Error("[Federation] Role=node requires both CentralURL and NodeKey");
  if (federationRole === "node" && antiCheat.hitChecks !== "block")
    throw new Error("[AntiCheat] HitChecks must be Block when [Federation] Role=node");
  const federation = Object.freeze({
    role: federationRole,
    region: String(fedValue("Region", "XD_FEDERATION_REGION", "")).trim(),
    mongoUrl: String(fedValue("MongoURL", "XD_MONGO_URL", "")).trim(),
    mongoDatabase: String(fedValue("MongoDatabase", "XD_MONGO_DATABASE", "battlecat")).trim() || "battlecat",
    redisUrl: String(fedValue("RedisURL", "XD_REDIS_URL", "")).trim(),
    centralUrl: centralUrl.replace(/\/+$/, ""),
    nodeKey,
    enforceVersion: fedFlag("EnforceVersion", "XD_FEDERATION_ENFORCE_VERSION", true),
    requiredVersion: String(fedValue("RequiredVersion", "XD_FEDERATION_REQUIRED_VERSION", "")).trim(),
    sync: Object.freeze({
      progression: fedFlag("SyncProgression", "XD_FEDERATION_SYNC_PROGRESSION", false),
      playlists: fedFlag("SyncPlaylists", "XD_FEDERATION_SYNC_PLAYLISTS", false),
      friends: fedFlag("SyncFriends", "XD_FEDERATION_SYNC_FRIENDS", false),
    }),
    antiExploit: Object.freeze({
      maxXpPerMinute: fedWhole("MaxXpPerMinute", "XD_MAX_XP_PER_MINUTE", 1500, 100, 100_000),
      maxMatchXp: fedWhole("MaxMatchXp", "XD_MAX_MATCH_XP", 25000, 500, 1_000_000),
      maxWeaponXpPerMatch: fedWhole("MaxWeaponXpPerMatch", "XD_MAX_WEAPON_XP_PER_MATCH", 15000, 500, 1_000_000),
      maxHourlyXp: fedWhole("MaxHourlyXp", "XD_MAX_HOURLY_XP", 60000, 1000, 5_000_000),
      minMatchSeconds: fedWhole("MinMatchSeconds", "XD_MIN_MATCH_SECONDS", 30, 0, 3600),
    }),
  });
  const extValue = (name, env, fallback) => environment[env] ?? extensionValues[name.toLowerCase()] ?? fallback;
  const extFlag = (name, env, fallback) => {
    const setting = String(extValue(name, env, fallback)).toLowerCase();
    if (!["true", "false", "1", "0"].includes(setting)) throw new Error(`[Extensions] ${name} must be true or false`);
    return setting === "true" || setting === "1";
  };
  const extWhole = (name, env, fallback, min, max) => {
    const text = String(extValue(name, env, fallback));
    const number = Number(text);
    if (!/^\d+$/.test(text) || number < min || number > max) throw new Error(`[Extensions] ${name} must be a whole number from ${min} to ${max}`);
    return number;
  };
  const extensionsEnabled = extFlag("Enabled", "XD_EXTENSIONS_ENABLED", false);
  const extensionsSecret = String(extValue("Secret", "XD_EXTENSIONS_SECRET", "")).trim();
  if (extensionsEnabled && extensionsSecret.length < 16)
    throw new Error("[Extensions] Secret must be at least 16 characters when Enabled=true");
  const extensions = Object.freeze({
    enabled: extensionsEnabled,
    port: extWhole("Port", "XD_EXTENSIONS_PORT", 11009, 1, 65535),
    region: String(extValue("Region", "XD_EXTENSIONS_LOCAL_REGION", "EU")).trim().slice(0, 32) || "EU",
    label: String(extValue("Label", "XD_EXTENSIONS_LOCAL_LABEL", "EU (Main)")).trim().slice(0, 64) || "EU (Main)",
    secret: extensionsSecret,
    spilloverSeconds: extWhole("SpilloverSeconds", "XD_EXTENSIONS_SPILLOVER_SECONDS", 20, 0, 120),
  });
  const name = value("Name", "SERVER_NAME", "BattleCat");
  const wsPort = port("WebSocketPort", "WS_PORT", 8443);
  const keyStorePort = port("KeyStorePort", "XD_KEY_STORE_PORT", 11000);
  const proxyListPort = port("ProxyListPort", "XD_PROXY_LIST_PORT", 11001);
  const publicWebSocketUrl = value("PublicWebSocketURL", "PUBLIC_WEBSOCKET_URL", "");
  if (publicWebSocketUrl) {
    const parsed = new URL(publicWebSocketUrl);
    if (parsed.protocol !== "wss:" || parsed.username || parsed.password || parsed.pathname !== "/" || parsed.search || parsed.hash)
      throw new Error("PublicWebSocketURL must be a WSS origin without a path or credentials");
  }
  // Links the in-game overlay offers; the game client opens them with the shell.
  const link = (key, environment) => {
    const address = value(key, environment, "");
    const parsed = URL.canParse(address) ? new URL(address) : null;
    if (address && (parsed?.protocol !== "https:" || parsed.username || parsed.password || address.length > 512))
      throw new Error(`${key} must be an HTTPS address without credentials`);
    return address;
  };
  const discordUrl = link("DiscordURL", "XD_DISCORD_URL"), githubUrl = link("GitHubURL", "XD_GITHUB_URL");
  const certDirectory = path.resolve(directory, value("CertificateDirectory", "XD_CERT_DIR", "certs"));
  const logDirectory = path.resolve(directory, value("LogDirectory", "XD_LOG_DIR", "logs"));
  const logLevel = value("Level", "LOG_LEVEL", "info");
  if (!["debug", "info", "warn", "error"].includes(logLevel)) throw new Error("Level must be debug, info, warn or error");
  const discordValue = (name, env, fallback) => environment[env] ?? discordValues[name.toLowerCase()] ?? fallback;
  const rawDiscordRoles = String(discordValue("RoleIDs", "DISCORD_ROLE_IDS", environment.DISCORD_ROLE_ID ?? "")).trim();
  const discordRoleIds = Object.freeze([...new Set(rawDiscordRoles.split(",").map(id => id.trim()).filter(Boolean))]);
  const rawQueueBypassRoles = String(discordValue("QueueBypassRoleIDs", "DISCORD_QUEUE_BYPASS_ROLE_IDS", "")).trim();
  const discordQueueBypassRoleIds = Object.freeze([...new Set(rawQueueBypassRoles.split(",").map(id => id.trim()).filter(Boolean))]);
  const discordRedirectUri = String(discordValue("RedirectURI", "DISCORD_REDIRECT_URI", "http://127.0.0.1:48291/callback")).trim() || "http://127.0.0.1:48291/callback";
  const discordMaxUsernameChangesText = String(discordValue("MaxUsernameChanges", "DISCORD_MAX_USERNAME_CHANGES", "2")).trim();
  const discordMaxUsernameChanges = Number(discordMaxUsernameChangesText);
  if (!/^\d+$/.test(discordMaxUsernameChangesText) || discordMaxUsernameChanges < 0 || discordMaxUsernameChanges > 100) {
    throw new Error("[Discord] MaxUsernameChanges must be a whole number from 0 to 100");
  }
  const discord = Object.freeze({
    clientId: String(discordValue("ClientID", "DISCORD_CLIENT_ID", "")).trim(),
    clientSecret: String(discordValue("ClientSecret", "DISCORD_CLIENT_SECRET", "")).trim(),
    guildId: String(discordValue("GuildID", "DISCORD_GUILD_ID", "")).trim(),
    roleIds: discordRoleIds,
    queueBypassRoleIds: discordQueueBypassRoleIds,
    redirectUri: discordRedirectUri,
    maxUsernameChanges: discordMaxUsernameChanges,
  });
  // Federated edge nodes delegate Discord OAuth to Central and do not hold Discord OAuth secrets.
  if (mode === "discord" && federationRole !== "node") {
    if (!discord.clientId) throw new Error("[Discord] ClientID is required when Mode=discord");
    if (!discord.clientSecret) throw new Error("[Discord] ClientSecret is required when Mode=discord");
    if (!/^\d{17,22}$/u.test(discord.guildId)) throw new Error("[Discord] GuildID must be a Discord server ID (snowflake)");
    for (const roleId of discord.roleIds) {
      if (!/^\d{17,22}$/u.test(roleId)) throw new Error(`[Discord] Invalid role ID in RoleIDs: ${roleId}`);
    }
    for (const roleId of discord.queueBypassRoleIds) {
      if (!/^\d{17,22}$/u.test(roleId)) throw new Error(`[Discord] Invalid role ID in QueueBypassRoleIDs: ${roleId}`);
    }
    const parsedRedirect = URL.canParse(discord.redirectUri) ? new URL(discord.redirectUri) : null;
    const loopback = parsedRedirect?.protocol === "http:" && parsedRedirect.hostname === "127.0.0.1" && Boolean(parsedRedirect.port);
    const secure = parsedRedirect?.protocol === "https:";
    if (!parsedRedirect || (!loopback && !secure) || parsedRedirect.username || parsedRedirect.password || parsedRedirect.search || parsedRedirect.hash)
      throw new Error("[Discord] RedirectURI must be http://127.0.0.1:<port>/<path> or an HTTPS URL without credentials or query");
  }
  const p2pValue = (name, env, fallback) => environment[env] ?? p2pValues[name.toLowerCase()] ?? fallback;
  const p2pFlag = (name, env, fallback) => {
    const setting = String(p2pValue(name, env, fallback)).toLowerCase();
    if (!["true", "false", "1", "0"].includes(setting)) throw new Error(`[PeerToPeer] ${name} must be true or false`);
    return setting === "true" || setting === "1";
  };
  const p2pWhole = (name, env, fallback, min, max) => {
    const text = String(p2pValue(name, env, fallback));
    const number = Number(text);
    if (!/^\d+$/.test(text) || number < min || number > max) throw new Error(`[PeerToPeer] ${name} must be a whole number from ${min} to ${max}`);
    return number;
  };
  const peerPort = p2pWhole("PeerPort", "XD_PEER_PORT", 11007, 1, 65534);
  const stunServers = Object.freeze(String(p2pValue("StunServers", "XD_PEER_STUN_SERVERS", "")).split(",").map(s => s.trim()).filter(Boolean));
  for (const entry of stunServers) {
    if (!/^[A-Za-z0-9.-]+:\d{1,5}$/.test(entry)) throw new Error(`[PeerToPeer] StunServers entry ${entry} must be host:port`);
  }
  const dedicated = flag("DedicatedEnabled", "XD_DEDICATED_ENABLED", true);
  const p2p = Object.freeze({
    enabled: p2pFlag("Enabled", "XD_PEER_ENABLED", false),
    port: peerPort,
    relay: p2pFlag("Relay", "XD_PEER_RELAY", true),
    maxRelayed: p2pWhole("MaxRelayedPlayers", "XD_PEER_MAX_RELAYED", 32, 0, 10000),
    relayKbit: p2pWhole("RelayKbitPerPlayer", "XD_PEER_RELAY_KBIT", 1500, 64, 100000),
    stunServers,
    bindLogins: p2pFlag("BindLoginsToAddress", "XD_PEER_BIND_LOGINS", true),
  });
  if (!dedicated && !p2p.enabled) {
    throw new Error("At least one of [Server] DedicatedEnabled or [PeerToPeer] Enabled must be true");
  }
  const backend = Object.freeze({
    host: listenAddress, port: backendPort, wsPort, authMode: mode, allowedBuilds, unlocks, maxPlayers, dedicated,
    unreleasedStoreItems: developer.unreleasedStoreItems, serverName: name, discordUrl, githubUrl,
    publicBackendUrl, publicWebSocketUrl, publicAddress, proxyListPort, keyStorePort, peerPort, p2p,
    tlsCert: path.resolve(certDirectory, value("Certificate", "TLS_CERT", "probe-server.pem")),
    tlsKey: path.resolve(certDirectory, value("PrivateKey", "TLS_KEY", "probe-server-key.pem")),
    authDataDirectory: path.resolve(directory, value("DataDirectory", "AUTH_DATA_DIRECTORY", "backend/data")),
    registrationEnabled: flag("RegistrationEnabled", "REGISTRATION_ENABLED", true),
    ipRateLimit: flag("IpRateLimit", "IP_RATE_LIMIT", true),
    sessionSeconds: whole("SessionSeconds", "SESSION_SECONDS", 86400, 60, 604800),
    maxBodyBytes: whole("MaxBodyBytes", "MAX_BODY_BYTES", 1_048_576, 1, 16_777_216),
    responseLatencyMs: whole("ResponseLatencyMs", "RESPONSE_LATENCY_MS", 250, 0, 5000),
    discoveryMode: flag("DiscoveryMode", "DISCOVERY_MODE", true),
    discoveryStatus: whole("DiscoveryStatus", "DISCOVERY_STATUS", 200, 100, 599),
    logFile: path.resolve(directory, environment.LOG_FILE ?? path.join(logDirectory, "backend.ndjson")),
    logLevel,
    logRequestBodies: flag("RequestBodies", "LOG_REQUEST_BODIES", false),
    logResponseBodies: flag("ResponseBodies", "LOG_RESPONSE_BODIES", false),
    consoleAddress: environment.XD_BACKEND_CONSOLE ?? "127.0.0.1:20098",
    proxyConsoleAddress: environment.XD_PROXY_CONSOLE ?? "127.0.0.1:20097",
    gamePorts: Object.freeze(Object.fromEntries(BUILDS.filter(b => allowedBuilds.includes(b.appBuildId)).map(b => [b.appBuildId, gamePorts[b.name]]))),
    useTls: true,
    federation,
    extensions,
    discord,
    bots,
    botXpMultiplier,
    antiCheat,
    serverIniPath: filename,
    collisionImprovements,
  });
  const logging = Object.freeze({
    proxyCapture: flag("ProxyCapture", "XD_PROXY_CAPTURE", false),
    gameServerTrace: value("GameServerTrace", "XD_GAMESERVER_TRACE", ""),
    netcodeDebug: flag("NetcodeDebug", "XD_NETCODE_DEBUG", false),
    matchRecordingsMB: whole("MatchRecordingsMB", "XD_MATCH_RECORDINGS_MB", 0, 0, 10_000_000),
  });
  return Object.freeze({ name, mode, allowedBuilds, listenAddress, publicAddress, maxConnections, maxPlayers, dedicated, unlocks, developer,
    publicBackendUrl, publicWebSocketUrl, backendPort, wsPort, keyStorePort, proxyListPort,
    proxyPort, gamePorts, p2p, practice, worlds, antiCheat, lobbyMinutes, votingSeconds, playerWaitSeconds, bots, botXpMultiplier, collisionImprovements, lagCompensation, network, federation, extensions, discord, certDirectory, logDirectory, backend, logging });
}

const configured = loadServerConfig();
// In dedicated/hybrid mode, serve only allowed builds whose data pack is installed; pure P2P hosts fetch their own.
const packs = !configured.dedicated && configured.p2p.enabled
  ? { served: configured.allowedBuilds, unserved: [] }
  : servedBuilds(BUILDS, configured.allowedBuilds, DATA_DIRECTORY);
const settings = Object.freeze({ ...configured, allowedBuilds: Object.freeze(packs.served) });
const unservedBuilds = packs.unserved;
const address = process.env.XD_GAMESERVER_ADDRESS || settings.publicAddress;
const listenAddress = settings.listenAddress;
const gameServerBuilds = BUILDS.filter(build => settings.allowedBuilds.includes(build.appBuildId))
  .map(build => ({ name: build.name, appBuildId: build.appBuildId, port: settings.gamePorts[build.name] }));

function sessionEnvironment(logs, environment = process.env, config = settings) {
  const settings = config;
  const { backend } = settings;
  const endpoints = BUILDS.filter(build => settings.allowedBuilds.includes(build.appBuildId));
  const gameAddress = environment.XD_GAMESERVER_ADDRESS || settings.publicAddress;
  return {
    ...environment,
    HOST: settings.listenAddress,
    PORT: String(settings.backendPort),
    WS_PORT: String(settings.wsPort),
    AUTH_MODE: settings.mode,
    DISCORD_CLIENT_ID: settings.discord.clientId,
    DISCORD_CLIENT_SECRET: settings.discord.clientSecret,
    DISCORD_GUILD_ID: settings.discord.guildId,
    DISCORD_ROLE_IDS: settings.discord.roleIds.join(","),
    DISCORD_QUEUE_BYPASS_ROLE_IDS: settings.discord.queueBypassRoleIds.join(","),
    DISCORD_REDIRECT_URI: settings.discord.redirectUri,
    DISCORD_MAX_USERNAME_CHANGES: String(settings.discord.maxUsernameChanges),
    XD_ALLOWED_BUILDS: settings.allowedBuilds.join(","),
    XD_UNLOCKS: settings.unlocks.join(","),
    XD_UNRELEASED_STORE_ITEMS: String(settings.developer.unreleasedStoreItems),
    SERVER_NAME: settings.name,
    PUBLIC_BACKEND_URL: settings.publicBackendUrl,
    PUBLIC_WEBSOCKET_URL: settings.publicWebSocketUrl,
    TLS_CERT: backend.tlsCert,
    TLS_KEY: backend.tlsKey,
    XD_CERT_DIR: settings.certDirectory,
    AUTH_DATA_DIRECTORY: backend.authDataDirectory,
    REGISTRATION_ENABLED: String(backend.registrationEnabled),
    IP_RATE_LIMIT: String(backend.ipRateLimit),
    SESSION_SECONDS: String(backend.sessionSeconds),
    MAX_BODY_BYTES: String(backend.maxBodyBytes),
    RESPONSE_LATENCY_MS: String(backend.responseLatencyMs),
    DISCOVERY_MODE: String(backend.discoveryMode),
    DISCOVERY_STATUS: String(backend.discoveryStatus),
    XD_LISTEN_ADDRESS: settings.listenAddress,
    XD_PUBLIC_ADDRESS: settings.publicAddress,
    XD_KEY_STORE_PORT: String(settings.keyStorePort),
    XD_PROXY_LIST_PORT: String(settings.proxyListPort),
    XD_PROXY_PORT: String(settings.proxyPort),
    XD_PROXY_MAX_CONNECTIONS: String(settings.maxConnections),
    XD_MAX_PLAYERS: String(settings.maxPlayers),
    XD_PROXY_ID: "0",
    XD_GAMESERVER_ENDPOINTS: endpoints
      .map((b) => `${b.appBuildId}=${gameAddress}:${settings.gamePorts[b.name]}`)
      .join(","),
    XD_DEDICATED_ENABLED: String(settings.dedicated),
    XD_PEER_ENABLED: String(settings.p2p.enabled),
    ...(settings.p2p.enabled ? { XD_PEER_PORT: String(settings.p2p.port) } : {}),
    XD_PEER_RELAY: String(settings.p2p.relay),
    XD_PEER_MAX_RELAYED: String(settings.p2p.maxRelayed),
    XD_PEER_RELAY_KBIT: String(settings.p2p.relayKbit),
    XD_PEER_STUN_SERVERS: settings.p2p.stunServers.join(","),
    XD_PEER_BIND_LOGINS: String(settings.p2p.bindLogins),
    // Byte-symmetric UUID avoids REST/native UUID byte-order differences.
    XD_LOCAL_PARTY_ID: "11111111-1111-1111-1111-111111111111",
    // Hold the group play token in BC_WaitForModeStage long enough for the client to unload the
    // previous world and finish level_frontend streaming (manager.flags bit 0x10) before
    // BC_SwitchGameServerStage sets loadRequested; later channels must not replay it.
    XD_GROUP_TOKEN_RESPONSE_DELAY_MS:
      environment.XD_GROUP_TOKEN_RESPONSE_DELAY_MS ?? "6000",
    // Post-match return unloads a full gameplay map before level_frontend finishes streaming; give
    // slower disks/CPUs extra headroom before BC_SwitchGameServerStage requests bc_frontend.
    XD_MENU_RETURN_DELAY_MS:
      environment.XD_MENU_RETURN_DELAY_MS ?? "7500",
    // A map name from data/content/maps.json; bc_frontend is the menu map.
    XD_GAMESERVER_MAP: environment.XD_GAMESERVER_MAP ?? "bc_frontend",
    XD_GAMESERVER_WORLD: environment.XD_GAMESERVER_WORLD ?? "menu",
    // Brief grace period after Keel join before opening runtime streams; frontend streaming is
    // already finished during XD_GROUP_TOKEN_RESPONSE_DELAY_MS before BC_SwitchGameServerStage.
    XD_GAMESERVER_RUNTIME_DELAY_MS:
      environment.XD_GAMESERVER_RUNTIME_DELAY_MS ?? "250",
    XD_GAMESERVER_ADMIN: environment.XD_GAMESERVER_ADMIN ?? "127.0.0.1:20099",
    // Player inventories and equipped cosmetics, for the game server and the panel.
    XD_BACKEND_CONSOLE: backend.consoleAddress,
    // Returns players to the menu, for the game server's Leave Match.
    XD_PROXY_CONSOLE: environment.XD_PROXY_CONSOLE ?? "127.0.0.1:20097",
    XD_MATCH_VOTING_SECONDS: String(settings.votingSeconds),
    XD_MATCH_PLAYER_WAIT_SECONDS: String(settings.playerWaitSeconds),
    XD_MATCH_LOBBY_MINUTES: String(settings.lobbyMinutes),
    XD_MATCH_BOTS: settings.bots,
    XD_MATCH_BOT_XP_MULTIPLIER: String(settings.botXpMultiplier),
    XD_COLLISION_IMPROVEMENTS: String(settings.collisionImprovements),
    XD_LAG_COMPENSATION: String(settings.lagCompensation),
    XD_DATAGRAM_MOVEMENT: String(settings.network.datagramMovement),
    XD_DATAGRAM_INPUT: String(settings.network.datagramInput),
    XD_COMPACT_FORMAT: String(settings.network.compactFormat),
    XD_POSITION_ROUNDING: String(settings.network.positionRounding),
    XD_FEDERATION_ROLE: settings.federation.role,
    XD_FEDERATION_REGION: settings.federation.region,
    XD_MONGO_URL: settings.federation.mongoUrl,
    XD_MONGO_DATABASE: settings.federation.mongoDatabase,
    XD_REDIS_URL: settings.federation.redisUrl,
    XD_CENTRAL_URL: settings.federation.centralUrl,
    XD_NODE_KEY: settings.federation.nodeKey,
    XD_FEDERATION_ENFORCE_VERSION: String(settings.federation.enforceVersion),
    XD_FEDERATION_REQUIRED_VERSION: settings.federation.requiredVersion,
    XD_FEDERATION_SYNC_PROGRESSION: String(settings.federation.sync.progression),
    XD_FEDERATION_SYNC_PLAYLISTS: String(settings.federation.sync.playlists),
    XD_FEDERATION_SYNC_FRIENDS: String(settings.federation.sync.friends),
    XD_MAX_XP_PER_MINUTE: String(settings.federation.antiExploit.maxXpPerMinute),
    XD_MAX_MATCH_XP: String(settings.federation.antiExploit.maxMatchXp),
    XD_MAX_WEAPON_XP_PER_MATCH: String(settings.federation.antiExploit.maxWeaponXpPerMatch),
    XD_MAX_HOURLY_XP: String(settings.federation.antiExploit.maxHourlyXp),
    XD_MIN_MATCH_SECONDS: String(settings.federation.antiExploit.minMatchSeconds),
    XD_EXTENSIONS_ENABLED: String(settings.extensions.enabled),
    ...(settings.extensions.enabled ? {
      XD_EXTENSIONS_PORT: String(settings.extensions.port),
      XD_EXTENSIONS_SECRET: settings.extensions.secret,
    } : {}),
    XD_EXTENSIONS_LOCAL_REGION: settings.extensions.region,
    XD_EXTENSIONS_LOCAL_LABEL: settings.extensions.label,
    XD_EXTENSIONS_SPILLOVER_SECONDS: String(settings.extensions.spilloverSeconds),
    XD_GAMESERVER_PRACTICE_SESSION_MINUTES: String(settings.practice.sessionMinutes),
    XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE: settings.practice.loadoutChange,
    XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD: String(settings.practice.playersPerWorld),
    XD_GAMESERVER_PRACTICE_ZOMBIE_HORDE: settings.practice.zombieHorde,
    XD_GAMESERVER_PRACTICE_ABILITY_BOTS: String(settings.practice.abilityBots),
    XD_GAMESERVER_MAX_WORLDS: String(settings.worlds.maxWorlds),
    XD_GAMESERVER_TICK_RATE: String(settings.worlds.tickRate),
    XD_GAMESERVER_HIT_CHECKS: settings.antiCheat.hitChecks,
    XD_GAMESERVER_NOCLIP_LOCK: settings.antiCheat.noclipLock,
    // QUIC transport tracing is opt-in, e.g. XD_GAMESERVER_TRACE=quinn_proto=trace,quinn=debug.
    LOG_LEVEL: backend.logLevel,
    LOG_REQUEST_BODIES: String(backend.logRequestBodies),
    LOG_RESPONSE_BODIES: String(backend.logResponseBodies),
    XD_PROXY_CAPTURE: settings.logging.proxyCapture ? "1" : "0",
    XD_GAMESERVER_TRACE: settings.logging.gameServerTrace,
    XD_NETCODE_DEBUG: String(settings.logging.netcodeDebug),
    XD_MATCH_RECORDINGS_MB: String(settings.logging.matchRecordingsMB),
    // Not among this start's logs, which are deleted by the number of starts and not by size.
    XD_MATCH_RECORDINGS_DIR: path.join(settings.logDirectory, "recordings"),
    LOG_FILE: path.join(logs, "backend.ndjson"),
  };
}
module.exports = { address, listenAddress, settings, unservedBuilds, loadServerConfig, gameServerBuilds, sessionEnvironment };
