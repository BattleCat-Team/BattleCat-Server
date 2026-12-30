// HTTP routes on the central hub for interconnected community edge nodes (/revival/v1/federation/*).
import { createHash } from "node:crypto";
import fs from "node:fs";
import { createProgression } from "../progression.js";
import { createInventory } from "../inventory.js";
import { exportQuests, loadCustomQuests } from "../custom-quests.js";

const FEDERATION_PREFIX = "/revival/v1/federation/";
const PLAYER_SNAPSHOT_PATH = /^\/revival\/v1\/federation\/players\/([^/]+)\/snapshot$/u;
const PLAYER_ACTION_PATH = /^\/revival\/v1\/federation\/players\/([^/]+)\/([a-z-]+)$/u;
const FRIENDS_PATH = /^\/revival\/v1\/federation\/friends\/([^/]+)$/u;
const FRIENDS_SUB_PATH = /^\/revival\/v1\/federation\/friends\/([^/]+)\/(search|action)$/u;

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

/// Extracts only `[Playlist <build>.<key>]` sections from server.ini so community nodes can mirror
/// Central's exact playlists without seeing any other Central configuration.
export function extractPlaylistIni(serverIniPath) {
  if (!serverIniPath || !fs.existsSync(serverIniPath)) {
    return { revision: createHash("sha256").update("").digest("hex").slice(0, 16), text: "" };
  }
  const raw = fs.readFileSync(serverIniPath, "utf8");
  const out = [];
  let inPlaylist = false;
  for (const line of raw.split(/\r?\n/u)) {
    const trimmed = line.trim();
    if (trimmed.startsWith("[")) {
      inPlaylist = /^\[Playlist [a-z0-9]+\.[a-z0-9-]+\]$/iu.test(trimmed);
      if (inPlaylist) {
        if (out.length) out.push("");
        out.push(trimmed);
      }
    } else if (inPlaylist && trimmed && !/^[;#]/u.test(trimmed)) {
      out.push(trimmed);
    }
  }
  const text = out.length ? `${out.join("\n")}\n` : "";
  const revision = createHash("sha256").update(text).digest("hex").slice(0, 16);
  return { revision, text };
}

function normalizeVersion(version) {
  return String(version ?? "").trim().replace(/-dirty$/u, "");
}

export function createFederationRouter({ config, auth, federationStore, antiExploit, logger, centralVersion = "", inventory: sharedInventory = null, rewards = null }) {
  const inventory = sharedInventory ?? (auth ? createInventory(auth, config) : null);
  const progression = auth ? createProgression(auth, inventory, null, rewards) : null;
  const quests = exportQuests(loadCustomQuests());

  function expectedVersion() {
    const configured = String(config.federation?.requiredVersion ?? "").trim();
    if (configured) return configured;
    return normalizeVersion(centralVersion);
  }

  function isVersionOutdated(nodeVersion) {
    if (config.federation?.enforceVersion === false) return false;
    const expected = expectedVersion();
    if (!expected) return false;
    return normalizeVersion(nodeVersion) !== expected;
  }

  function progressionPolicy() {
    return {
      botXpMultiplier: config.botXpMultiplier ?? 0.25,
      bots: config.bots ?? "random",
      unlocks: inventory ? inventory.getUnlocks().unlocks : [...(config.unlocks ?? [])],
      unreleasedStoreItems: Boolean(config.unreleasedStoreItems),
      hitChecks: "block",
      limits: antiExploit.limits,
      quests,
    };
  }

  function checkProgressionAllowed(node) {
    if (!node.allowProgression) {
      return { status: 403, body: { error: "node_progression_disabled", message: "This node is not authorized to sync progression." } };
    }
    if (node.outdated) {
      return { status: 409, body: { error: "node_outdated", message: "This node is outdated. Official progression sync is paused until it updates." } };
    }
    if (node.hitChecks !== "block") {
      return { status: 403, body: { error: "anticheat_required", message: "Anti-cheat HitChecks=Block is required for progression sync." } };
    }
    return null;
  }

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
      const reportedVersion = String(payload.version ?? "").trim();
      const outdated = isVersionOutdated(reportedVersion);
      const hitChecks = String(payload.hitChecks ?? "block").toLowerCase();
      if (hitChecks !== "block") {
        federationStore.recordAnomaly(node.id, "", "anticheat_not_blocking", { hitChecks });
        logger?.warn?.("federation.node_anticheat_weak", { nodeId: node.id, hitChecks });
      }
      if (outdated) {
        logger?.warn?.("federation.node_outdated", { nodeId: node.id, reportedVersion, expectedVersion: expectedVersion() });
      }
      const requestedSync = payload.requestedSync && typeof payload.requestedSync === "object"
        ? {
            progression: Boolean(payload.requestedSync.progression),
            playlists: Boolean(payload.requestedSync.playlists),
            friends: Boolean(payload.requestedSync.friends),
          }
        : { progression: false, playlists: false, friends: false };
      const updated = await federationStore.recordHeartbeat(node.id, {
        publicAddress: payload.publicAddress ?? "",
        players: Number(payload.players) || 0,
        builds: Array.isArray(payload.builds) ? payload.builds : [],
        botXpMultiplier: payload.botXpMultiplier ?? null,
        unlocksEnabled: Boolean(payload.unlocksEnabled),
        version: reportedVersion,
        outdated,
        hitChecks,
        requestedSync,
      });
      return {
        status: 200,
        body: {
          ok: true,
          nodeId: updated.id,
          status: updated.status,
          outdated: updated.outdated,
          centralVersion: expectedVersion(),
          effectiveSync: updated.effectiveSync,
          progressionPolicy: progressionPolicy(),
          allowRanked: updated.effectiveSync.progression,
          maxXpMultiplier: updated.maxXpMultiplier,
          limits: antiExploit.limits,
        },
      };
    }

    // Delegated Discord OAuth flow: community nodes never hold Discord ClientSecret.
    if (method === "POST" && pathname === "/revival/v1/federation/auth/discord/start") {
      try {
        return { status: 200, body: auth.discordStart() };
      } catch (error) {
        return { status: error.status ?? 400, body: { error: error.code ?? "discord_start_failed", message: error.message } };
      }
    }

    if (method === "POST" && pathname === "/revival/v1/federation/auth/discord/exchange") {
      const payload = parseJson(body);
      if (!payload || typeof payload.code !== "string" || typeof payload.state !== "string") {
        return { status: 400, body: { error: "invalid_request", message: "Missing Discord authorization code or state." } };
      }
      try {
        const result = await auth.discordExchangeForNode(payload.code, payload.state);
        return { status: 200, body: result };
      } catch (error) {
        return { status: error.status ?? 401, body: { error: error.code ?? "discord_auth_failed", message: error.message } };
      }
    }

    if (method === "POST" && pathname === "/revival/v1/federation/auth/sso/exchange") {
      const payload = parseJson(body);
      if (!payload || typeof payload.handoffCode !== "string") {
        return { status: 400, body: { error: "invalid_request", message: "Missing SSO handoff code." } };
      }
      const handoff = await federationStore.consumeSsoHandoff(payload.handoffCode);
      if (!handoff) {
        return { status: 401, body: { error: "invalid_sso_code", message: "Your BattleCat sign-in handoff expired. Please sign in again." } };
      }
      try {
        const identity = auth.federatedIdentity(handoff.profileId, { queueBypass: handoff.queueBypass });
        return { status: 200, body: identity };
      } catch (error) {
        return { status: error.status ?? 403, body: { error: error.code ?? "account_unavailable", message: error.message } };
      }
    }

    // Central ban list sync (always enabled for federated nodes).
    if (method === "GET" && pathname === "/revival/v1/federation/bans") {
      return { status: 200, body: { banned: auth.listBannedProfiles() } };
    }

    // Central anti-cheat reporting (always enabled for federated nodes).
    if (method === "POST" && pathname === "/revival/v1/federation/anticheat/report") {
      const payload = parseJson(body);
      if (!payload || !payload.profileId) {
        return { status: 400, body: { error: "invalid_anticheat_report" } };
      }
      const account = auth.findAccount(String(payload.profileId));
      const stored = federationStore.recordAntiCheatReport(node.id, node.name, {
        ...payload,
        username: payload.username || account?.username || "",
      });
      logger?.warn?.("federation.anticheat_report", {
        nodeId: node.id,
        nodeName: node.name,
        profileId: stored.profileId,
        username: stored.username,
        shotsOverCadence: stored.shotsOverCadence,
        implausibleMoves: stored.implausibleMoves,
        rejectedHits: stored.rejectedHits,
      });
      return { status: 200, body: { ok: true, id: stored.id } };
    }

    // Playlist sync (opt-in, authorized by Central).
    if (method === "GET" && pathname === "/revival/v1/federation/playlists") {
      if (!node.allowPlaylists) {
        return { status: 403, body: { error: "node_playlists_disabled", message: "Playlist sync is disabled for this node." } };
      }
      return { status: 200, body: extractPlaylistIni(config.serverIniPath) };
    }

    // Friends sync (opt-in, authorized by Central).
    const friendsSubMatch = FRIENDS_SUB_PATH.exec(pathname);
    if (friendsSubMatch) {
      if (!node.allowFriends) {
        return { status: 403, body: { error: "node_friends_disabled", message: "Friends sync is disabled for this node." } };
      }
      const profileId = decodeURIComponent(friendsSubMatch[1]).toLowerCase();
      const sub = friendsSubMatch[2];
      if (method === "GET" && sub === "search") {
        const q = url.searchParams.get("q")?.trim() ?? "";
        if (!q || Buffer.byteLength(q) > 64) return { status: 400, body: { error: "invalid_search" } };
        return { status: 200, body: { players: auth.searchPlayers(profileId, q) } };
      }
      if (method === "POST" && sub === "action") {
        const payload = parseJson(body);
        if (!payload || typeof payload.peerId !== "string" || typeof payload.action !== "string") {
          return { status: 400, body: { error: "invalid_request" } };
        }
        const failure = auth.changeFriendship(profileId, payload.peerId.toLowerCase(), payload.action);
        if (failure) {
          return { status: failure.endsWith("_not_found") ? 404 : 409, body: { error: failure } };
        }
        return { status: 200, body: { ok: true } };
      }
    }

    const friendsMatch = FRIENDS_PATH.exec(pathname);
    if (method === "GET" && friendsMatch) {
      if (!node.allowFriends) {
        return { status: 403, body: { error: "node_friends_disabled", message: "Friends sync is disabled for this node." } };
      }
      const profileId = decodeURIComponent(friendsMatch[1]).toLowerCase();
      const rels = auth.relationships(profileId).map((r) => ({
        ...r,
        centralOnline: auth.activeBuilds().some((b) => auth.isPlaying(r.id, b)),
      }));
      return { status: 200, body: { relationships: rels } };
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
      const blocked = checkProgressionAllowed(node);
      if (blocked) return blocked;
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

    // POST /revival/v1/federation/players/:profileId/<action>
    const playerActionMatch = PLAYER_ACTION_PATH.exec(pathname);
    if (method === "POST" && playerActionMatch) {
      const profileId = decodeURIComponent(playerActionMatch[1]);
      const action = playerActionMatch[2];
      const payload = parseJson(body);
      if (!payload) return { status: 400, body: { error: "invalid_json" } };

      if (action === "username") {
        try {
          const updated = auth.changeUsernameForNode(profileId, String(payload.username ?? ""));
          return { status: 200, body: updated };
        } catch (error) {
          return { status: error.status ?? 400, body: { error: error.code ?? "username_change_failed", message: error.message } };
        }
      }

      const blocked = checkProgressionAllowed(node);
      if (blocked) return blocked;
      try {
        switch (action) {
          case "match-left":
            progression.recordLeave(profileId, JSON.stringify(payload.leave ?? payload));
            federationStore.syncPlayerProgression(auth, profileId);
            return { status: 200, body: { ok: true } };
          case "equip":
            inventory.equip(profileId, String(payload.build), String(payload.slot), String(payload.item));
            federationStore.syncPlayerProgression(auth, profileId);
            return { status: 200, body: { ok: true } };
          case "loadout": {
            const saved = inventory.saveLoadout(profileId, String(payload.build), String(payload.index), String(payload.mode), JSON.stringify(payload.loadout));
            federationStore.syncPlayerProgression(auth, profileId);
            return { status: 200, body: saved };
          }
          case "select-loadout":
            inventory.selectLoadout(profileId, String(payload.build), String(payload.kind), String(payload.value));
            return { status: 200, body: { ok: true } };
          case "select-playlists":
            inventory.selectPlaylists(profileId, String(payload.build), String(payload.list));
            return { status: 200, body: { ok: true } };
          case "activate-booster": {
            const res = inventory.activateBooster(profileId, String(payload.build), String(payload.store));
            federationStore.syncPlayerProgression(auth, profileId);
            return { status: 200, body: res };
          }
          case "use-boosters":
            inventory.useBoosters(profileId, String(payload.participation), Number(payload.weaponMs), Number(payload.factionMs));
            federationStore.syncPlayerProgression(auth, profileId);
            return { status: 200, body: { ok: true } };
          case "legacy-opt-in": {
            const res = progression.legacyOptIn(profileId, String(payload.group));
            federationStore.syncPlayerProgression(auth, profileId);
            return { status: 200, body: res };
          }
          case "prestige-start": {
            const res = progression.startPrestige(profileId, String(payload.build));
            federationStore.syncPlayerProgression(auth, profileId);
            return { status: 200, body: res };
          }
          case "prestige-unlock": {
            const res = progression.unlockPrestigeGear(profileId, String(payload.itemUid));
            federationStore.syncPlayerProgression(auth, profileId);
            return { status: 200, body: res };
          }
          default:
            return { status: 404, body: { error: "unknown_player_action" } };
        }
      } catch (error) {
        return { status: 400, body: { error: "player_action_failed", message: error.message } };
      }
    }

    if (method === "POST" && pathname === "/revival/v1/federation/matches/start") {
      const blocked = checkProgressionAllowed(node);
      if (blocked) return blocked;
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
      const blocked = checkProgressionAllowed(node);
      if (blocked) return blocked;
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
        requireNonce: payload.requireNonce !== false,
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
