const { spawn } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const net = require("node:net");
const { randomBytes } = require("node:crypto");
const serverDirectory = path.resolve(process.argv[2] || __dirname);
const root = path.resolve(serverDirectory, "..");
// A package carries its own data folder; a source checkout uses the repository's.
const packagedData = path.join(serverDirectory, "data");
process.env.XD_DATA_DIR = fs.existsSync(packagedData) ? packagedData : path.join(root, "data");
const {
  listenAddress,
  settings,
  unservedBuilds,
  gameServerBuilds,
  sessionEnvironment,
} = require(path.join(serverDirectory, "config.cjs"));
// Channel IDs restart each launch; separate captures to avoid mixing connections.
const logs = path.join(
  settings.logDirectory,
  `session-${new Date().toISOString().replace(/[:.]/g, "-")}-${process.pid}`,
);
function pruneOldSessions(logDirectory, maxSessions = 10, maxAgeMs = 7 * 24 * 60 * 60 * 1000) {
  try {
    if (!fs.existsSync(logDirectory)) return;
    const cutoff = Date.now() - maxAgeMs;
    const sessions = fs.readdirSync(logDirectory, { withFileTypes: true })
      .filter((entry) => entry.isDirectory() && entry.name.startsWith("session-"))
      .map((entry) => {
        const full = path.join(logDirectory, entry.name);
        return { full, mtimeMs: fs.statSync(full).mtimeMs };
      })
      .sort((a, b) => b.mtimeMs - a.mtimeMs);
    for (let i = 0; i < sessions.length; i += 1) {
      if (i >= maxSessions || sessions[i].mtimeMs < cutoff) {
        fs.rmSync(sessions[i].full, { recursive: true, force: true });
      }
    }
  } catch {}
}
const children = new Set();
let stopping = false;
function stop(code = 0) {
  if (stopping) return;
  stopping = true;
  process.exitCode = code;
  for (const child of children) child.kill();
}
process.on("SIGINT", () => stop());
process.on("SIGTERM", () => stop());
// The control panel (server/panel) stops the services by closing this process's input.
if (process.env.BATTLECAT_STOP_ON_STDIN_END === "1") process.stdin.on("end", () => stop()).resume();
function launch(name, args, cwd, env, executable = process.execPath) {
  const out = fs.openSync(path.join(logs, `${name}.stdout`), "a");
  const err = fs.openSync(path.join(logs, `${name}.stderr`), "a");
  const child = spawn(executable, args, {
    cwd,
    env,
    windowsHide: true,
    stdio: ["ignore", out, err],
  });
  fs.closeSync(out);
  fs.closeSync(err);
  children.add(child);
  child.on("error", (error) => {
    console.error(`${name}: ${error.message}`);
    stop(1);
  });
  child.on("exit", (code) => {
    children.delete(child);
    if (!stopping) {
      console.error(`${name} exited (${code}). See ${logs}`);
      stop(1);
    }
  });
  return child;
}
function portAvailable(port) {
  return new Promise((resolve, reject) => {
    const listener = net.createServer();
    listener.once("error", (error) =>
      reject(new Error(`Port ${port}: ${error.message}`)),
    );
    listener.listen(port, listenAddress, () => listener.close(resolve));
  });
}
const binaryName = process.platform === "win32" ? "battlecat-gameserver.exe" : "battlecat-gameserver";
const packagedBinary = path.join(serverDirectory, "bin", binaryName);
const gameServerBinary = fs.existsSync(packagedBinary) ? packagedBinary : path.join(
  root,
  "build",
  "cargo",
  "release",
  binaryName,
);
// The server announces its version first, so each build needs its own listener.
(async () => {
  const dedicated = settings.dedicated;
  const p2p = settings.p2p.enabled;
  const isNode = settings.federation.role === "node";
  if (dedicated) {
    if (!fs.existsSync(gameServerBinary))
      throw new Error(
        `Game server is missing. Build BattleCat.sln (Release|x64) in ${root} first.`,
      );
    for (const { build, reason } of unservedBuilds)
      console.log(`${build} is not served: ${reason}. Install it on the panel's Data packs page.`);
    if (!gameServerBuilds.length)
      throw new Error("No season can be served. Install a data pack on the panel's Data packs page.");
  }
  if (!isNode) {
    const ports = [settings.backendPort, settings.wsPort, settings.keyStorePort,
      settings.proxyListPort, settings.proxyPort, settings.proxyPort + 1,
      ...(p2p ? [settings.p2p.port] : [])];
    for (const port of ports)
      await portAvailable(port);
  }
  pruneOldSessions(settings.logDirectory);
  fs.mkdirSync(logs, { recursive: true });
  const env = sessionEnvironment(logs);
  if (!isNode) env.XD_MATCHMAKING_KEY = randomBytes(32).toString("hex");
  const backend = launch(
    "backend",
    ["src/main.js"],
    path.join(serverDirectory, "backend"),
    env,
  );
  const proxy = isNode ? null : launch(
    "proxy",
    [
      path.join(serverDirectory, "proxy/src/main.cjs"),
      path.join(logs, "proxy"),
    ],
    root,
    env,
  );
  if (dedicated) {
    const gameserver = launch(
      "gameserver",
      [
        path.join(logs, "gameserver"),
        ...gameServerBuilds.map((b) => `${b.name}=${listenAddress}:${b.port}`),
      ],
      root,
      env,
      gameServerBinary,
    );
    if (isNode) {
      console.log(
        `Starting regional gameserver node (${settings.federation.region || "default"}) -> ${settings.federation.centralUrl}: relay PID ${backend.pid}, game server PID ${gameserver.pid}.`,
      );
    } else {
      const modeLabel = p2p ? " (dedicated + peer-to-peer hybrid mode)" : "";
      console.log(
        `Starting backend PID ${backend.pid}, proxy PID ${proxy.pid}, game server PID ${gameserver.pid}${modeLabel}.`,
      );
    }
  } else {
    console.log(
      `Starting backend PID ${backend.pid}, proxy PID ${proxy.pid} (peer-to-peer mode).`,
    );
  }
  console.log(
    `Logs: ${logs}\nKeep this window open. Ctrl+C stops all services.`,
  );
})().catch((error) => {
  console.error(error.message);
  stop(1);
});
