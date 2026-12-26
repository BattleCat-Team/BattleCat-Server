// Edge-node federation client (used when [Federation] Role=node).
// Authenticates against the Central BattleCat hub with a revocable NodeKey and manages:
//   - Always-on: delegated Discord auth & SSO, central ban sync, version check, anti-cheat reporting
//   - Opt-in (requested locally + authorized by Central): progression (+ canonical settings), playlists, friends
import https from "node:https";
import http from "node:http";

const REQUEST_TIMEOUT_MS = 10_000;

export function createFederationClient({
  centralUrl,
  nodeKey,
  publicAddress = "",
  allowedBuilds = [],
  botXpMultiplier = 0.25,
  bots = "random",
  unlocks = [],
  unreleasedStoreItems = false,
  hitChecks = "block",
  version = "",
  requestedSync = { progression: false, playlists: false, friends: false },
  logger,
}) {
  const base = centralUrl.replace(/\/+$/, "");
  const isHttps = base.startsWith("https:");
  // Self-signed LAN/dev certificates on Central can be allowed via XD_CENTRAL_INSECURE_TLS=1.
  const rejectUnauthorized = process.env.XD_CENTRAL_INSECURE_TLS !== "1";

  const state = {
    connected: false,
    nodeId: null,
    status: "unknown",
    outdated: false,
    centralVersion: "",
    effectiveSync: {
      progression: false,
      playlists: false,
      friends: false,
    },
    progressionPolicy: null,
    lastPlaylistRevision: null,
  };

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
          else reject(Object.assign(
            new Error(parsed?.message || parsed?.error || `Central HTTP ${res.statusCode}`),
            { status: res.statusCode, code: parsed?.error, body: parsed },
          ));
        });
      });
      req.on("timeout", () => req.destroy(new Error("Central federation request timed out")));
      req.on("error", reject);
      if (body) req.write(body);
      req.end();
    });
  }

  async function heartbeat(players = 0) {
    const reply = await request("POST", "/revival/v1/federation/heartbeat", {
      publicAddress,
      players,
      builds: allowedBuilds,
      botXpMultiplier,
      bots,
      unlocks,
      unlocksEnabled: unlocks.length > 0,
      unreleasedStoreItems,
      hitChecks,
      version,
      requestedSync: {
        progression: Boolean(requestedSync?.progression),
        playlists: Boolean(requestedSync?.playlists),
        friends: Boolean(requestedSync?.friends),
      },
    });
    state.connected = true;
    state.nodeId = reply.nodeId ?? state.nodeId;
    state.status = reply.status ?? "active";
    state.outdated = Boolean(reply.outdated);
    state.centralVersion = String(reply.centralVersion ?? "");
    if (reply.effectiveSync && typeof reply.effectiveSync === "object") {
      state.effectiveSync = {
        progression: Boolean(reply.effectiveSync.progression),
        playlists: Boolean(reply.effectiveSync.playlists),
        friends: Boolean(reply.effectiveSync.friends),
      };
    }
    if (reply.progressionPolicy && typeof reply.progressionPolicy === "object") {
      state.progressionPolicy = reply.progressionPolicy;
    }
    return reply;
  }

  // Delegated Discord OAuth & SSO
  const discordStart = () => request("POST", "/revival/v1/federation/auth/discord/start", {});
  const discordExchange = (code, oauthState) =>
    request("POST", "/revival/v1/federation/auth/discord/exchange", { code, state: oauthState });
  const ssoExchange = (handoffCode) =>
    request("POST", "/revival/v1/federation/auth/sso/exchange", { handoffCode });
  const changeUsername = (profileId, username) =>
    request("POST", `/revival/v1/federation/players/${encodeURIComponent(profileId)}/username`, { username });

  // Central bans & anti-cheat
  const fetchBans = () => request("GET", "/revival/v1/federation/bans");
  const reportAntiCheat = (report) => request("POST", "/revival/v1/federation/anticheat/report", report);

  // Playlists
  const fetchPlaylists = () => request("GET", "/revival/v1/federation/playlists");

  // Friends
  const fetchFriends = (profileId) =>
    request("GET", `/revival/v1/federation/friends/${encodeURIComponent(profileId)}`);
  const searchFriends = (profileId, query) =>
    request("GET", `/revival/v1/federation/friends/${encodeURIComponent(profileId)}/search?q=${encodeURIComponent(query)}`);
  const friendAction = (profileId, peerId, action) =>
    request("POST", `/revival/v1/federation/friends/${encodeURIComponent(profileId)}/action`, { peerId, action });

  // Sessions & progression
  const verifySession = (sessionId, profileId, appBuildId) =>
    request("POST", "/revival/v1/federation/sessions/verify", { sessionId, profileId, appBuildId });

  const fetchPlayerSnapshot = (profileId, appBuildId) =>
    request("GET", `/revival/v1/federation/players/${encodeURIComponent(profileId)}/snapshot?build=${encodeURIComponent(appBuildId)}`);

  const startMatch = (matchId, botRatio = 0) =>
    request("POST", "/revival/v1/federation/matches/start", { matchId, botRatio });

  const reportMatch = ({ profileId, matchId, match, botRatio = 0, requireNonce = false }) =>
    request("POST", "/revival/v1/federation/matches/report", {
      profileId, matchId, match, botRatio, requireNonce,
    });

  const playerAction = (profileId, action, payload) =>
    request("POST", `/revival/v1/federation/players/${encodeURIComponent(profileId)}/${action}`, payload);

  const reportMatchLeft = (profileId, leave) => playerAction(profileId, "match-left", { leave });
  const equip = (profileId, build, slot, item) => playerAction(profileId, "equip", { build, slot, item });
  const saveLoadout = (profileId, build, index, mode, loadout) => playerAction(profileId, "loadout", { build, index, mode, loadout });
  const selectLoadout = (profileId, build, kind, value) => playerAction(profileId, "select-loadout", { build, kind, value });
  const selectPlaylists = (profileId, build, list) => playerAction(profileId, "select-playlists", { build, list });
  const activateBooster = (profileId, build, store) => playerAction(profileId, "activate-booster", { build, store });
  const useBoosters = (profileId, participation, weaponMs, factionMs) => playerAction(profileId, "use-boosters", { participation, weaponMs, factionMs });
  const legacyOptIn = (profileId, group) => playerAction(profileId, "legacy-opt-in", { group });
  const prestigeStart = (profileId, build) => playerAction(profileId, "prestige-start", { build });
  const prestigeUnlock = (profileId, itemUid) => playerAction(profileId, "prestige-unlock", { itemUid });

  let timer = null;
  function startHeartbeats(intervalMs = 30_000, hooks = {}) {
    const tick = async () => {
      try {
        const players = typeof hooks.getPlayerCount === "function" ? hooks.getPlayerCount() : 0;
        const reply = await heartbeat(players);
        if (hooks.onHeartbeat) await hooks.onHeartbeat(reply, state);
      } catch (error) {
        state.connected = false;
        logger?.warn?.("federation.heartbeat_failed", { message: error.message, status: error.status });
      }
      try {
        const bans = await fetchBans();
        if (hooks.onBans && Array.isArray(bans?.banned)) await hooks.onBans(bans.banned);
      } catch (error) {
        logger?.warn?.("federation.bans_sync_failed", { message: error.message, status: error.status });
      }
      if (state.effectiveSync.playlists) {
        try {
          const playlists = await fetchPlaylists();
          if (hooks.onPlaylists && playlists && playlists.revision !== state.lastPlaylistRevision) {
            state.lastPlaylistRevision = playlists.revision;
            await hooks.onPlaylists(playlists);
          }
        } catch (error) {
          logger?.warn?.("federation.playlists_sync_failed", { message: error.message, status: error.status });
        }
      } else if (state.lastPlaylistRevision !== null && hooks.onPlaylistsDisabled) {
        state.lastPlaylistRevision = null;
        await hooks.onPlaylistsDisabled();
      }
    };
    void tick();
    timer = setInterval(() => void tick(), intervalMs);
    timer.unref();
  }

  function close() {
    if (timer) {
      clearInterval(timer);
      timer = null;
    }
  }

  function publicStatus() {
    return {
      role: "node",
      centralUrl: base,
      connected: state.connected,
      outdated: state.outdated,
      centralVersion: state.centralVersion || undefined,
      sync: { ...state.effectiveSync },
      antiCheat: true,
      centralBans: true,
    };
  }

  return Object.freeze({
    centralUrl: base,
    get state() { return state; },
    get effectiveSync() { return state.effectiveSync; },
    publicStatus,
    heartbeat,
    discordStart,
    discordExchange,
    ssoExchange,
    changeUsername,
    fetchBans,
    reportAntiCheat,
    fetchPlaylists,
    fetchFriends,
    searchFriends,
    friendAction,
    verifySession,
    fetchPlayerSnapshot,
    startMatch,
    reportMatch,
    reportMatchLeft,
    equip,
    saveLoadout,
    selectLoadout,
    selectPlaylists,
    activateBooster,
    useBoosters,
    legacyOptIn,
    prestigeStart,
    prestigeUnlock,
    startHeartbeats,
    close,
  });
}
