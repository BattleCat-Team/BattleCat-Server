// HTTP routes on the central hub for interconnected edge nodes (/revival/v1/federation/*).
import { createProgression } from "../progression.js";
import { createInventory } from "../inventory.js";

const FEDERATION_PREFIX = "/revival/v1/federation/";
const PLAYER_SNAPSHOT_PATH = /^\/revival\/v1\/federation\/players\/([^/]+)\/snapshot$/u;

export function isFederationPath(pathname) {
  return pathname.startsWith(FEDERATION_PREFIX);
}

function parseNodeKey(headers) {
  const auth = String(headers.authorization ?? "");
  const match = /^NodeKey\s+(\S+)$/u.exec(auth);
  return match ? match[1] : null;
}

function parseJson(body) {
  if (!body || !body.length) return {};
  try {
    const parsed = JSON.parse(body.toString("utf8"));
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export function createFederationRouter({ config, auth, federationStore, antiExploit, logger }) {
  const inventory = auth ? createInventory(auth, config) : null;
  const progression = auth ? createProgression(auth, inventory) : null;

  return async function handleFederationRequest({ method, url, headers, body }) {
    if (config.federation?.role !== "central" || !federationStore) {
      return { status: 404, body: { error: "federation_disabled" } };
    }
    const rawKey = parseNodeKey(headers);
    const node = rawKey ? await federationStore.authenticateNode(rawKey) : null;
    if (!node) {
      return { status: 401, body: { error: "invalid_node_key" } };
    }
    if (!node.authorized) {
      logger?.warn?.("federation.rejected_node", { nodeId: node.id, status: node.status, path: url.pathname });
      return { status: 403, body: { error: "node_not_authorized", status: node.status } };
    }

    const pathname = url.pathname;

    // POST /revival/v1/federation/heartbeat
    if (method === "POST" && pathname === "/revival/v1/federation/heartbeat") {
      const payload = parseJson(body);
      if (!payload) return { status: 400, body: { error: "invalid_json" } };
      await federationStore.recordHeartbeat(node.id, {
        publicAddress: payload.publicAddress ?? "",
        players: Number(payload.players) || 0,
        builds: Array.isArray(payload.builds) ? payload.builds : [],
        botXpMultiplier: payload.botXpMultiplier ?? null,
        unlocksEnabled: Boolean(payload.unlocksEnabled),
      });
      return {
        status: 200,
        body: {
          ok: true,
          nodeId: node.id,
          status: node.status,
          allowRanked: node.allowRanked,
          maxXpMultiplier: node.maxXpMultiplier,
          limits: antiExploit.limits,
        },
      };
    }

    // POST /revival/v1/federation/sessions/verify
    if (method === "POST" && pathname === "/revival/v1/federation/sessions/verify") {
      const payload = parseJson(body);
      if (!payload || !payload.sessionId || !payload.profileId || !payload.appBuildId) {
        return { status: 400, body: { error: "missing_session_fields" } };
      }
      try {
        auth.checkGameSession(String(payload.sessionId), String(payload.profileId), String(payload.appBuildId));
        return { status: 200, body: { valid: true } };
      } catch (error) {
        return { status: 401, body: { valid: false, error: error.code ?? "invalid_session", message: error.message } };
      }
    }

    // GET /revival/v1/federation/players/:profileId/snapshot?build=<appBuildId>
    const snapshotMatch = PLAYER_SNAPSHOT_PATH.exec(pathname);
    if (method === "GET" && snapshotMatch) {
      const profileId = decodeURIComponent(snapshotMatch[1]);
      const build = url.searchParams.get("build");
      if (!build) return { status: 400, body: { error: "missing_build" } };
      try {
        const player = inventory.player(profileId, build);
        const prog = progression.get(profileId, build);
        return { status: 200, body: { player, progression: prog } };
      } catch (error) {
        return { status: 404, body: { error: "player_not_found", message: error.message } };
      }
    }

    // POST /revival/v1/federation/matches/start
    if (method === "POST" && pathname === "/revival/v1/federation/matches/start") {
      const payload = parseJson(body);
      if (!payload || !payload.matchId) return { status: 400, body: { error: "missing_match_id" } };
      const nonce = await antiExploit.issueMatchNonce({
        nodeId: node.id,
        matchId: String(payload.matchId),
        botRatio: payload.botRatio ?? 0,
      });
      return { status: 200, body: { ok: true, matchId: nonce.matchId, startedAt: nonce.startedAt } };
    }

    // POST /revival/v1/federation/matches/report
    if (method === "POST" && pathname === "/revival/v1/federation/matches/report") {
      if (!node.allowRanked) {
        return { status: 403, body: { error: "node_unranked", message: "This node is not allowed to submit progression." } };
      }
      const payload = parseJson(body);
      if (!payload || !payload.profileId || !payload.match || typeof payload.match !== "object") {
        return { status: 400, body: { error: "invalid_match_report" } };
      }
      const profileId = String(payload.profileId);
      const matchId = String(payload.matchId ?? payload.match?.lastMatchResult?.matchId ?? "");
      const check = await antiExploit.validateMatchReport({
        nodeId: node.id,
        profileId,
        matchId,
        payload: payload.match,
        botRatio: payload.botRatio ?? 0,
        requireNonce: Boolean(payload.requireNonce ?? true),
        nodeMaxXpMultiplier: node.maxXpMultiplier,
      });
      if (check.rejected) {
        const anomaly = federationStore.recordAnomaly(node.id, profileId, check.reason, { matchId });
        logger?.warn?.("federation.match_rejected", { nodeId: node.id, profileId, matchId, reason: check.reason, quarantined: anomaly.quarantined });
        return { status: 422, body: { error: check.reason, quarantined: anomaly.quarantined } };
      }
      if (check.anomalies.length > 0) {
        const anomaly = federationStore.recordAnomaly(node.id, profileId, check.anomalies.join(","), { matchId });
        logger?.warn?.("federation.match_clamped", { nodeId: node.id, profileId, matchId, anomalies: check.anomalies, quarantined: anomaly.quarantined });
      }
      try {
        const delta = progression.recordMatch(profileId, JSON.stringify(check.payload));
        federationStore.recordMatchStats(node.id, check.payload.xpGained ?? 0);
        federationStore.syncPlayerProgression(auth, profileId);
        return { status: 200, body: { ok: true, delta, clamped: check.anomalies.length > 0, anomalies: check.anomalies } };
      } catch (error) {
        return { status: 400, body: { error: "record_match_failed", message: error.message } };
      }
    }

    return { status: 404, body: { error: "unknown_federation_route" } };
  };
}
