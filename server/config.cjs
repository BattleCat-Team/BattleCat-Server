const path = require("node:path");
const fs = require("node:fs");
const net = require("node:net");
const { BUILDS, parseAllowedBuilds } = require("./backend/src/build-policy.cjs");
const { CATEGORIES, parseUnlocks } = require("./backend/src/store-items.cjs");

function loadServerConfig(directory = __dirname, environment = process.env) {
  const filename = path.join(directory, "server.ini");
  const values = Object.create(null);
  const unlockValues = Object.create(null);
  const developerValues = Object.create(null);
  let section = "";
  if (fs.existsSync(filename)) {
    for (const raw of fs.readFileSync(filename, "utf8").split(/\r?\n/)) {
      const line = raw.trim();
      if (/^\[.*\]$/.test(line)) section = line.slice(1, -1).trim().toLowerCase();
      if (!line || /^[;#\[]/.test(line)) continue;
      const equal = line.indexOf("=");
      if (equal < 1) throw new Error("Invalid setting in server.ini");
      const key = line.slice(0, equal).trim(), setting = line.slice(equal + 1).trim();
      if (section === "unlocks") unlockValues[key] = setting;
      else if (section === "developer") developerValues[key.toLowerCase()] = setting;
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
  const mode = value("Mode", "AUTH_MODE", "open");
  if (!["open", "accounts"].includes(mode)) throw new Error("Mode must be 'open' or 'accounts'");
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
  const proxyPort = port("ProxyPort", "XD_PROXY_PORT", 11005);
  if (proxyPort === 65535) throw new Error("ProxyPort must leave room for its ping port");
  const allowedBuilds = parseAllowedBuilds(value("AllowedBuilds", "XD_ALLOWED_BUILDS", "all"));
  const whole = (name, env, fallback, min, max) => {
    const text = String(value(name, env, fallback));
    const number = Number(text);
    if (!/^\d+$/.test(text) || number < min || number > max) throw new Error(`${name} must be a whole number from ${min} to ${max}`);
    return number;
  };
  const loadoutChange = String(value("LoadoutChange", "XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "Immediate")).toLowerCase();
  if (!["immediate", "respawn"].includes(loadoutChange)) throw new Error("LoadoutChange must be 'Immediate' or 'Respawn'");
  // Each build's listener: <Name>Port in server.ini, otherwise the profile's default port.
  const gamePorts = Object.freeze(Object.fromEntries(BUILDS.map(build => [build.name,
    port(build.name[0].toUpperCase() + build.name.slice(1) + "Port", `XD_GAMESERVER_${build.name.toUpperCase()}_PORT`, build.defaultPort)])));
  const practice = Object.freeze({
    sessionMinutes: whole("SessionMinutes", "XD_GAMESERVER_PRACTICE_SESSION_MINUTES", 60, 1, 1440),
    loadoutChange,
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
  return Object.freeze({ name: value("Name", "SERVER_NAME", "XDefiant Revival"), mode, allowedBuilds, listenAddress, publicAddress, maxConnections, unlocks, developer,
    publicBackendUrl, backendPort, wsPort: port("WebSocketPort", "WS_PORT", 8443),
    keyStorePort: port("KeyStorePort", "XD_KEY_STORE_PORT", 11000),
    proxyListPort: port("ProxyListPort", "XD_PROXY_LIST_PORT", 11001),
    proxyPort, gamePorts, practice });
}

const settings = loadServerConfig();
const address = process.env.XD_GAMESERVER_ADDRESS || settings.publicAddress;
const listenAddress = settings.listenAddress;
const gameServerBuilds = BUILDS.filter(build => settings.allowedBuilds.includes(build.appBuildId))
  .map(build => ({ name: build.name, appBuildId: build.appBuildId, port: settings.gamePorts[build.name] }));

function sessionEnvironment(logs, environment = process.env) {
  return {
    ...environment,
    HOST: settings.listenAddress,
    PORT: String(settings.backendPort),
    WS_PORT: String(settings.wsPort),
    AUTH_MODE: settings.mode,
    XD_ALLOWED_BUILDS: settings.allowedBuilds.join(","),
    XD_UNLOCKS: settings.unlocks.join(","),
    XD_UNRELEASED_STORE_ITEMS: String(settings.developer.unreleasedStoreItems),
    SERVER_NAME: settings.name,
    PUBLIC_BACKEND_URL: settings.publicBackendUrl,
    XD_LISTEN_ADDRESS: settings.listenAddress,
    XD_PUBLIC_ADDRESS: settings.publicAddress,
    XD_KEY_STORE_PORT: String(settings.keyStorePort),
    XD_PROXY_LIST_PORT: String(settings.proxyListPort),
    XD_PROXY_PORT: String(settings.proxyPort),
    XD_PROXY_MAX_CONNECTIONS: String(settings.maxConnections),
    XD_PROXY_ID: "0",
    XD_GAMESERVER_ENDPOINTS: gameServerBuilds
      .map((b) => `${b.appBuildId}=${address}:${b.port}`)
      .join(","),
    // Byte-symmetric UUID avoids REST/native UUID byte-order differences.
    XD_LOCAL_PARTY_ID: "11111111-1111-1111-1111-111111111111",
    // Wait for the initial group channels before assigning; later channels must not replay it.
    XD_GROUP_TOKEN_RESPONSE_DELAY_MS:
      environment.XD_GROUP_TOKEN_RESPONSE_DELAY_MS ?? "250",
    // A map name from data/content/maps.json; bc_frontend is the menu map.
    XD_GAMESERVER_MAP: environment.XD_GAMESERVER_MAP ?? "bc_frontend",
    XD_GAMESERVER_WORLD: environment.XD_GAMESERVER_WORLD ?? "menu",
    // The frontend must stay loaded briefly after join before world info arrives.
    XD_GAMESERVER_RUNTIME_DELAY_MS:
      environment.XD_GAMESERVER_RUNTIME_DELAY_MS ?? "2000",
    XD_GAMESERVER_ADMIN: environment.XD_GAMESERVER_ADMIN ?? "127.0.0.1:20099",
    // Player inventories and equipped cosmetics, for the game server and the panel.
    XD_BACKEND_CONSOLE: environment.XD_BACKEND_CONSOLE ?? "127.0.0.1:20098",
    // Returns players to the menu, for the game server's Leave Match.
    XD_PROXY_CONSOLE: environment.XD_PROXY_CONSOLE ?? "127.0.0.1:20097",
    XD_GAMESERVER_PRACTICE_SESSION_MINUTES: String(settings.practice.sessionMinutes),
    XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE: settings.practice.loadoutChange,
    // QUIC transport tracing is opt-in, e.g. XD_GAMESERVER_TRACE=quinn_proto=trace,quinn=debug.
    LOG_REQUEST_BODIES: "true",
    LOG_RESPONSE_BODIES: "true",
    LOG_FILE: path.join(logs, "backend.ndjson"),
  };
}
module.exports = { address, listenAddress, settings, loadServerConfig, gameServerBuilds, sessionEnvironment };
