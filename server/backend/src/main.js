import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { loadConfig } from "./config.js";
import { createLogger } from "./logger.js";
import { createAuthService } from "./auth/service.js";
import { close, createBackendServer, listen } from "./server.js";
import { closeWebSocket, createWebSocketServer, listenWebSocket } from "./websocket.js";
import { createConsole } from "./console.js";
import { createPartyService } from "./parties.js";
import { createQueueService } from "./queue.js";
import { createInventory } from "./inventory.js";
import { backendVersion } from "./router.js";
import { createFederationStore } from "./federation/store.js";
import { createAntiExploit } from "./federation/anti-exploit.js";
import { createFederationClient } from "./federation/client.js";
import ubi from "./ubi.cjs";

const config = loadConfig();
// start_services.cjs redirects the console into a file without a size limit, so only a terminal gets a copy.
const logger = createLogger({ filePath: config.logFile, level: config.logLevel, consoleOutput: Boolean(process.stdout.isTTY) });
let wsServer = null;

const federationRole = config.federation?.role ?? "standalone";
const federationClient = federationRole === "node"
  ? createFederationClient({
      centralUrl: config.federation.centralUrl,
      nodeKey: config.federation.nodeKey,
      publicAddress: config.publicAddress,
      allowedBuilds: config.allowedBuilds,
      botXpMultiplier: config.botXpMultiplier,
      bots: config.bots,
      unlocks: config.unlocks,
      unreleasedStoreItems: config.unreleasedStoreItems,
      hitChecks: config.antiCheat?.hitChecks ?? "block",
      version: backendVersion,
      requestedSync: config.federation.sync,
      logger,
    })
  : null;

const auth = createAuthService({
  directory: config.authDataDirectory,
  mode: config.authMode,
  allowedBuilds: config.allowedBuilds,
  registrationEnabled: config.registrationEnabled,
  ipRateLimit: config.ipRateLimit,
  sessionSeconds: config.sessionSeconds,
  discord: config.discord,
  federationClient,
  presenceChanged(profileId, online, time) {
    const content = { friendProfileId: profileId, lastModifiedAt: ubi.ubiTime(time),
      onlineStatus: online ? "online" : "offline", previousOnlineStatus: online ? "offline" : "online" };
    for (const { id, accepted } of auth.relationships(profileId))
      if (accepted) wsServer?.notify(id, "FRIENDS_STATUS_CHANGED", content,
        { sourceProfileId: profileId, datePosted: content.lastModifiedAt });
  },
});
const partyService = createPartyService({ auth, notify: (...message) => wsServer?.notify(...message) });
const queueService = createQueueService({ maxPlayers: config.maxPlayers ?? -1, activeProfiles: () => auth.activeGameProfiles() });
const inventory = createInventory(auth, config);
const hostingState = {
  dedicated: config.dedicated !== false,
  p2p: Boolean(config.p2p?.enabled),
  dedicatedAvailable: config.dedicated !== false,
  p2pAvailable: Boolean(config.p2p?.enabled),
};
const federationStore = federationRole === "central"
  ? await createFederationStore({ directory: config.authDataDirectory, federation: config.federation, logger })
  : null;
if (federationStore) await federationStore.hydrateProgression(auth);
const antiExploit = federationStore
  ? createAntiExploit({ limits: config.federation.antiExploit, redis: federationStore.redis })
  : null;
const syncedPlaylistsFile = path.join(config.authDataDirectory, "synced-playlists.ini");
if (federationClient) {
  federationClient.startHeartbeats(30_000, {
    getPlayerCount: () => auth.activeGameProfiles().size,
    onHeartbeat(reply, state) {
      if (state.outdated) {
        logger.warn("federation.version_outdated", { localVersion: backendVersion, centralVersion: state.centralVersion });
      }
      if (state.effectiveSync.progression && reply.progressionPolicy) {
        inventory.applyProgressionPolicy(reply.progressionPolicy);
        const policy = reply.progressionPolicy;
        if (Math.abs((policy.botXpMultiplier ?? 0.25) - (config.botXpMultiplier ?? 0.25)) > 1e-6
            || String(policy.bots ?? "").toLowerCase() !== String(config.bots ?? "").toLowerCase()) {
          logger.warn("federation.progression_settings_mismatch", {
            local: { botXpMultiplier: config.botXpMultiplier, bots: config.bots },
            central: { botXpMultiplier: policy.botXpMultiplier, bots: policy.bots },
          });
        }
      }
    },
    onBans(bannedProfileIds) {
      const result = auth.syncCentralBans(bannedProfileIds);
      if (result.updated > 0) {
        logger.info("federation.bans_synced", result);
      }
    },
    onPlaylists({ revision, text }) {
      const tmp = `${syncedPlaylistsFile}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, text ?? "", "utf8");
      fs.renameSync(tmp, syncedPlaylistsFile);
      logger.info("federation.playlists_synced", { revision, bytes: Buffer.byteLength(text ?? "") });
    },
    onPlaylistsDisabled() {
      if (fs.existsSync(syncedPlaylistsFile)) {
        fs.unlinkSync(syncedPlaylistsFile);
        logger.info("federation.playlists_unsynced", {});
      }
    },
  });
} else if (fs.existsSync(syncedPlaylistsFile)) {
  try { fs.unlinkSync(syncedPlaylistsFile); } catch { /* ignore stale sync file */ }
}

const server = createBackendServer({
  config, logger, auth, partyService, queueService, hostingState, federationStore, antiExploit, federationClient, inventory,
});
wsServer = config.useTls ? createWebSocketServer({ config, logger, auth }) : null;
const backendConsole = config.consoleAddress
  ? createConsole({
      address: config.consoleAddress, auth, config, logger, partyService, queueService,
      hostingState, federationStore, federationClient, inventory,
    })
  : null;
const partyTimer = setInterval(() => {
  try { partyService.prune(); } catch (error) { logger.error("party.prune_failed", { message: error?.message }); }
}, 1000).unref();
const presenceTimer = setInterval(() => {
  try { auth.pruneGamePresence(); } catch (error) { logger.error("presence.prune_failed", { message: error?.message }); }
}, 5000).unref();
process.on("unhandledRejection", (reason) => {
  logger.error("server.unhandled_rejection", { message: reason instanceof Error ? reason.message : String(reason) });
});

let shuttingDown = false;
async function shutdown(signal) {
  if (shuttingDown) return;
  shuttingDown = true;
  clearInterval(partyTimer);
  clearInterval(presenceTimer);
  logger.info("server.stopping", { signal });
  const forcedExit = setTimeout(() => process.exit(1), 10_000).unref();
  try {
    if (server) await close(server);
    if (wsServer) await closeWebSocket(wsServer);
    if (backendConsole) await new Promise((resolve) => backendConsole.server.close(resolve));
    if (federationClient) federationClient.close();
    if (federationStore) await federationStore.close();
    await auth.close();
    await logger.close();
    clearTimeout(forcedExit);
    process.exit(0);
  } catch (error) {
    logger.error("server.shutdown_failed", { message: error.message });
    process.exit(1);
  }
}

process.on("SIGINT", () => void shutdown("SIGINT"));
process.on("SIGTERM", () => void shutdown("SIGTERM"));

try {
  if (server) {
    const address = await listen(server, config);
    logger.info("server.started", {
      host: address.address,
      port: address.port,
      protocol: config.useTls ? "https" : "http",
      discoveryMode: config.discoveryMode,
    });
  } else {
    logger.info("federation.node_started", {
      centralUrl: config.federation.centralUrl,
      region: config.federation.region,
      publicAddress: config.publicAddress,
    });
  }
  if (wsServer) {
    const wsAddress = await listenWebSocket(wsServer, { host: config.host, port: config.wsPort });
    logger.info("ws.started", { host: wsAddress.address, port: wsAddress.port });
  }
  if (backendConsole) {
    await new Promise((resolve, reject) => backendConsole.server.once("error", reject)
      .listen(backendConsole.port, backendConsole.host, resolve));
    logger.info("console.started", { host: backendConsole.host, port: backendConsole.port });
  }
} catch (error) {
  logger.error("server.start_failed", { code: error.code, message: error.message });
  await close(server);
  if (wsServer) await closeWebSocket(wsServer);
  await auth.close();
  await logger.close();
  process.exit(1);
}
