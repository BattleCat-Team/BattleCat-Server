// Edge-node federation client (used when [Federation] Role=node).
// Authenticates against a Central BattleCat hub with a revocable NodeKey.
import https from "node:https";
import http from "node:http";

const REQUEST_TIMEOUT_MS = 10_000;

export function createFederationClient({ centralUrl, nodeKey, publicAddress = "", allowedBuilds = [], botXpMultiplier = 0.25, unlocks = [], logger }) {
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
      players,
      builds: allowedBuilds,
      botXpMultiplier,
      unlocksEnabled: unlocks.length > 0,
    });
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
    startMatch,
    reportMatch,
    startHeartbeats,
    close,
  });
}
