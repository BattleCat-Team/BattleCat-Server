// HTTP routes on the central hub for interconnected edge nodes (/revival/v1/federation/*).
import net from "node:net";
import { createProgression } from "../progression.js";
import { createInventory } from "../inventory.js";

const FEDERATION_PREFIX = "/revival/v1/federation/";
const PLAYER_SNAPSHOT_PATH = /^\/revival\/v1\/federation\/players\/([^/]+)\/snapshot$/u;
const PLAYER_ACTION_PATH = /^\/revival\/v1\/federation\/players\/([^/]+)\/action$/u;
const PROXY_ALLOWED_VERBS = new Set([
  "admit", "menu", "menu-departed", "menu-recover", "menu-party",
  "match-report", "match-joinable", "booster-queue", "matchmaking-token",
  "lobby-vote", "playlist-menu",
]);

function askProxyConsole(address, line) {
  const sep = address.lastIndexOf(":");
  const host = address.slice(0, sep).replace(/^\[(::1)\]$/u, "$1");
  const port = Number(address.slice(sep + 1));
  return new Promise((resolve, reject) => {
    const socket = net.connect(port, host, () => socket.write(`${line}\n`));
    const chunks = [];
    let bytes = 0;
    const fail = (message) => { socket.destroy(); reject(new Error(message)); };
    socket.setTimeout(5000, () => fail("Central proxy console timed out"));
    socket.on("error", () => fail("Central proxy console is unavailable"));
    socket.on("close", () => reject(new Error("Central proxy console closed")));
    socket.on("data", (chunk) => {
      chunks.push(chunk);
      bytes += chunk.length;
      if (bytes > 524_288) return fail("Central proxy console reply too large");
      if (chunk.at(-1) !== 10) return;
      const raw = Buffer.concat(chunks).toString("utf8").trimEnd();
      const space = raw.indexOf(" ");
      socket.destroy();
      if (raw.slice(0, space) === "ok") {
        try { resolve(JSON.parse(raw.slice(space + 1))); }
        catch { reject(new Error("Invalid JSON from Central proxy console")); }
      } else {
        reject(new Error(raw.slice(space + 1) || "Proxy console error"));
      }
    });
  });
}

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

export function createFederationRouter({ config, auth, partyService = null, federationStore, antiExploit, logger, askProxy = null, rewards = null }) {
  const inventory = auth ? createInventory(auth, config) : null;
  const progression = auth ? createProgression(auth, inventory, null, rewards) : null;
  const proxyAsk = askProxy ?? ((line) => askProxyConsole(config.proxyConsoleAddress ?? "127.0.0.1:20097", line));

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

    if (method === "POST" && pathname === "/revival/v1/federation/heartbeat") {
      const payload = parseJson(body);
      if (!payload) return { status: 400, body: { error: "invalid_json" } };
      await federationStore.recordHeartbeat(node.id, {
        publicAddress: payload.publicAddress ?? "",
        region: payload.region ?? "",
        gamePorts: payload.gamePorts ?? {},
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
        const rewardsTrack = rewards?.player(profileId, build) ?? null;
        const player = { ...inventory.player(profileId, build), rewardsTrack };
        const prog = progression.get(profileId, build);
        return { status: 200, body: { player, progression: prog } };
      } catch (error) {
        return { status: 404, body: { error: "player_not_found", message: error.message } };
      }
    }

    if (method === "GET" && pathname === "/revival/v1/federation/nodes") {
      return { status: 200, body: { nodes: federationStore.activeNodes() } };
    }

    // POST /revival/v1/federation/players/:profileId/action
    const actionMatch = PLAYER_ACTION_PATH.exec(pathname);
    if (method === "POST" && actionMatch) {
      const profileId = decodeURIComponent(actionMatch[1]);
      const payload = parseJson(body);
      if (!payload || typeof payload.action !== "string" || !Array.isArray(payload.args)) {
        return { status: 400, body: { error: "invalid_player_action" } };
      }
      const { action, args } = payload;
      try {
        let result;
        if (action === "equip" && args.length === 3) { inventory.equip(profileId, args[0], args[1], args[2]); result = {}; }
        else if (action === "loadout" && args.length === 4) { result = inventory.saveLoadout(profileId, args[0], args[1], args[2], args[3]); }
        else if (action === "select-playlists" && args.length === 2) { inventory.selectPlaylists(profileId, args[0], args[1]); result = {}; }
        else if (action === "select-loadout" && args.length === 3) { inventory.selectLoadout(profileId, args[0], args[1], args[2]); result = {}; }
        else if (action === "activate-booster" && args.length === 2) { result = inventory.activateBooster(profileId, args[0], args[1]); }
        else if (action === "use-boosters" && args.length === 3) { result = inventory.useBoosters(profileId, args[0], args[1], args[2]); }
        else if (action === "match-left" && args.length === 1) { progression.recordLeave(profileId, args[0]); result = {}; }
        else if (action === "legacy-opt-in" && args.length === 1) { result = progression.legacyOptIn(profileId, args[0]); }
        else if (action === "prestige-start" && args.length === 1) { result = progression.startPrestige(profileId, args[0]); }
        else if (action === "prestige-unlock" && args.length === 1) { result = progression.unlockPrestigeGear(profileId, args[0]); }
        else return { status: 400, body: { error: "unsupported_player_action", action } };
        federationStore.syncPlayerProgression(auth, profileId);
        return { status: 200, body: { ok: true, result } };
      } catch (error) {
        return { status: 400, body: { error: "player_action_failed", message: error.message } };
      }
    }

    // POST /revival/v1/federation/proxy/ask
    if (method === "POST" && pathname === "/revival/v1/federation/proxy/ask") {
      const payload = parseJson(body);
      const line = typeof payload?.line === "string" ? payload.line.trim() : "";
      if (!line || /[\r\n]/u.test(line)) return { status: 400, body: { error: "invalid_proxy_line" } };
      const verb = line.split(/\s+/u)[0];
      if (!PROXY_ALLOWED_VERBS.has(verb)) {
        return { status: 403, body: { error: "forbidden_proxy_verb", verb } };
      }
      try {
        const result = await proxyAsk(line);
        // Automatically register a server-issued match nonce when a regional node admits a player into a match.
        if (verb === "admit") {
          const matchId = result?.match?.id ?? (/^match-(.+)$/u.exec(String(result?.purpose ?? ""))?.[1] ?? "");
          if (matchId) {
            await antiExploit.ensureMatchNonce({ nodeId: node.id, matchId });
          }
        }
        return { status: 200, body: { ok: true, result } };
      } catch (error) {
        return { status: 400, body: { error: "proxy_ask_failed", message: error.message } };
      }
    }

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
        requireNonce: true,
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
