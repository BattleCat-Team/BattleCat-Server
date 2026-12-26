// Edge-node federation client (used when [Federation] Role=node).
// Authenticates against a Central BattleCat hub with a revocable NodeKey.
import https from "node:https";
import http from "node:http";
import net from "node:net";

const REQUEST_TIMEOUT_MS = 10_000;
const HTTP_REQUEST = /^[A-Z]+ \S+ HTTP\/\d/u;

export function createFederationClient({ centralUrl, nodeKey, publicAddress = "", region = "", gamePorts = {}, allowedBuilds = [], botXpMultiplier = 0.25, unlocks = [], logger }) {
  const base = centralUrl.replace(/\/+$/, "");
  const isHttps = base.startsWith("https:");
  // Self-signed LAN/dev certificates on Central can be allowed via XD_CENTRAL_INSECURE_TLS=1.
  const rejectUnauthorized = process.env.XD_CENTRAL_INSECURE_TLS !== "1";

  function request(method, pathname, payload = null) {
    return new Promise((resolve, reject) => {
      const target = new URL(`${base}${pathname}`);
      const body = payload !== null ? Buffer.from(JSON.stringify(payload), "utf8") : null;
      const transport = isHttps ? https : http;
      const req = transport.request(target, {
        method,
        timeout: REQUEST_TIMEOUT_MS,
        ...(isHttps ? { rejectUnauthorized } : {}),
        headers: {
          authorization: `NodeKey ${nodeKey}`,
          accept: "application/json",
          ...(body ? { "content-type": "application/json", "content-length": body.length } : {}),
        },
      }, (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8");
          let parsed = null;
          try { parsed = text ? JSON.parse(text) : {}; } catch { parsed = { raw: text }; }
          if (res.statusCode >= 200 && res.statusCode < 300) resolve(parsed);
          else reject(Object.assign(new Error(parsed?.message || parsed?.error || `Central HTTP ${res.statusCode}`), { status: res.statusCode, body: parsed }));
        });
      });
      req.on("timeout", () => req.destroy(new Error("Central federation request timed out")));
      req.on("error", reject);
      if (body) req.write(body);
      req.end();
    });
  }

  async function heartbeat(players = 0) {
    return request("POST", "/revival/v1/federation/heartbeat", {
      publicAddress,
      region,
      gamePorts,
      players,
      builds: allowedBuilds,
      botXpMultiplier,
      unlocksEnabled: unlocks.length > 0,
    });
  }

  async function playerAction(profileId, action, args) {
    const res = await request("POST", `/revival/v1/federation/players/${encodeURIComponent(profileId)}/action`, { action, args });
    return res.result;
  }

  async function proxyAsk(line) {
    const res = await request("POST", "/revival/v1/federation/proxy/ask", { line });
    return res.result;
  }

  /// Local loopback TCP bridge (127.0.0.1:20097) so a regional gameserver talks to Central Proxy over HTTPS+NodeKey.
  function createProxyBridge(address) {
    const sep = address.lastIndexOf(":");
    const host = address.slice(0, sep).replace(/^\[(::1)\]$/u, "$1");
    const port = Number(address.slice(sep + 1));
    if (!["127.0.0.1", "::1"].includes(host) || !Number.isInteger(port) || port < 1 || port > 65535) {
      throw new Error("XD_PROXY_CONSOLE must be a loopback host:port");
    }
    const server = net.createServer((socket) => {
      let buffer = "";
      let queue = Promise.resolve();
      socket.setEncoding("utf8");
      socket.on("error", () => socket.destroy());
      socket.on("data", (chunk) => {
        buffer += chunk;
        for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
          const line = buffer.slice(0, end).trim();
          buffer = buffer.slice(end + 1);
          if (!line || HTTP_REQUEST.test(line)) { socket.destroy(); return; }
          const work = proxyAsk(line);
          queue = queue.then(() => work).then(
            (value) => `ok ${JSON.stringify(value)}\n`,
            (error) => `error ${error.message}\n`,
          ).then((reply) => { if (!socket.destroyed) socket.write(reply); });
          work.catch(() => {});
        }
        if (Buffer.byteLength(buffer) > 65_536) socket.destroy();
      });
    });
    server.listen(port, host, () => {
      logger?.info?.("federation.proxy_bridge_started", { host, port, region });
    });
    return server;
  }

  async function verifySession(sessionId, profileId, appBuildId) {
    return request("POST", "/revival/v1/federation/sessions/verify", { sessionId, profileId, appBuildId });
  }

  async function fetchPlayerSnapshot(profileId, appBuildId) {
    const query = `?build=${encodeURIComponent(appBuildId)}`;
    return request("GET", `/revival/v1/federation/players/${encodeURIComponent(profileId)}/snapshot${query}`);
  }

  async function startMatch(matchId, botRatio = 0) {
    return request("POST", "/revival/v1/federation/matches/start", { matchId, botRatio });
  }

  async function reportMatch({ profileId, matchId, match, botRatio = 0, requireNonce = false }) {
    return request("POST", "/revival/v1/federation/matches/report", {
      profileId, matchId, match, botRatio, requireNonce,
    });
  }

  let timer = null;
  function startHeartbeats(intervalMs = 30_000) {
    const tick = () => {
      heartbeat().catch((error) => {
        logger?.warn?.("federation.heartbeat_failed", { message: error.message, status: error.status });
      });
    };
    tick();
    timer = setInterval(tick, intervalMs);
    timer.unref();
  }

  function close() {
    if (timer) {
      clearInterval(timer);
      timer = null;
    }
  }

  return Object.freeze({
    heartbeat,
    verifySession,
    fetchPlayerSnapshot,
    playerAction,
    proxyAsk,
    createProxyBridge,
    startMatch,
    reportMatch,
    startHeartbeats,
    close,
  });
}
