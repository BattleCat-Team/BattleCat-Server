import { createHash, randomUUID, X509Certificate } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { redactHeaders } from "./logger.js";
import { createAvatars } from "./avatars.js";
import { createPartyService } from "./parties.js";
import { createQueueService } from "./queue.js";
import { AuthError } from "./auth/service.js";
import { handleAuthRequest, isAuthPath } from "./auth/routes.js";
import { advertisedResponse } from "./endpoints.js";
import { gameToken, gameSessionResponse } from "./auth/game-routes.js";
import { createNewsService } from "./news.js";
import { createEntityService } from "./ubiservices/entities.js";
import { createStoreService } from "./ubiservices/store.js";
import { createBattlePassService } from "./ubiservices/battlepass.js";
import { createRewardsTrack } from "./rewards-track.js";
import { createInventory } from "./inventory.js";
import { createQuestSource } from "./quest-files.js";
import { ubiservicesResponse } from "./ubiservices/routes.js";
import { handleSocialRequest, isSocialPath } from "./social.js";
import { createFederationRouter, isFederationPath } from "./federation/routes.js";

// The commit the server was built from, shown by the in-game overlay so players can see the
// infrastructure version. Packaged servers carry a stamp written at build time; running from the
// source tree reads it from git; the package version is the last resort.
function resolveVersion() {
  try {
    return readFileSync(new URL("../build-commit.txt", import.meta.url), "utf8").trim();
  } catch { /* not a packaged server */ }
  try {
    const repo = fileURLToPath(new URL("../../..", import.meta.url));
    const commit = execFileSync("git", ["rev-parse", "--short", "HEAD"], { cwd: repo, encoding: "utf8" }).trim();
    const dirty = execFileSync("git", ["status", "--porcelain"], { cwd: repo, encoding: "utf8" }).trim();
    return commit + (dirty ? "-dirty" : "");
  } catch { /* git unavailable */ }
  try {
    return createRequire(import.meta.url)("../package.json").version;
  } catch { return ""; }
}
export const backendVersion = resolveVersion();

class RequestTooLargeError extends Error {
  constructor(limit) {
    super(`Request body exceeds ${limit} bytes`);
    this.name = "RequestTooLargeError";
  }
}

const BASE_HEADERS = Object.freeze({
  expires: "-1",
  "ubi-forwarded-by": "ue1-p-us-public-nginx-local",
  "strict-transport-security": "max-age=63072000",
  "x-frame-options": "DENY",
  "x-content-type-options": "nosniff",
});

const SESSION_PATH = /^\/v[23]\/profiles\/sessions$/u;
const PRIVATE_GAME_PATH = /\/(?:friends|accessTokens|parties\/invitations|parties\/[^/]+\/members(?:\/[^/]+)?)$/u;
const GAME_PATH = /^\/v\d+\//u;
const AUTH_BODY_LIMIT = 8192;

function write(response, status, body, headers = {}) {
  const binary = Buffer.isBuffer(body);
  const text = binary || body === null || body === undefined ? "" : JSON.stringify(body);
  const payload = binary ? body : Buffer.from(text, "utf8");
  response.writeHead(status, {
    "content-length": payload.length,
    ...(binary || !payload.length ? {} : { "content-type": "application/json; charset=utf-8" }),
    ...BASE_HEADERS,
    "ubi-transactionid": randomUUID(),
    ...headers,
  });
  response.end(payload);
  return binary ? payload : text;
}

async function readBody(request, limit) {
  const chunks = [];
  let length = 0;
  for await (const chunk of request) {
    length += chunk.length;
    if (length > limit) throw new RequestTooLargeError(limit);
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

function describeBody(buffer, includeText) {
  const result = { bytes: buffer.length, sha256: createHash("sha256").update(buffer).digest("hex") };
  if (includeText && buffer.length > 0) result.text = buffer.toString("utf8");
  return result;
}

/// The key of this server's certificate, which the match service shows too (SHA-256 of its public key).
function certificateKey(file) {
  const { publicKey } = new X509Certificate(readFileSync(file));
  return createHash("sha256").update(publicKey.export({ type: "spki", format: "der" })).digest("hex");
}

function readExtensionsState(config) {
  if (!config.extensions?.enabled || !config.authDataDirectory) return undefined;
  const file = path.join(config.authDataDirectory, "extensions.json");
  if (existsSync(file)) {
    try {
      const parsed = JSON.parse(readFileSync(file, "utf8"));
      if (parsed && Array.isArray(parsed.regions) && parsed.regions.length > 0) {
        return {
          localRegion: parsed.localRegion || config.extensions.region,
          localLabel: parsed.localLabel || config.extensions.label,
          regions: parsed.regions,
        };
      }
    } catch { /* fall back to local region only */ }
  }
  return {
    localRegion: config.extensions.region,
    localLabel: config.extensions.label,
    regions: [{
      id: "local",
      region: config.extensions.region,
      label: config.extensions.label,
      address: config.publicAddress || "127.0.0.1",
      pingPort: config.port ?? 443,
      online: true,
      local: true,
    }],
  };
}

function discovery(config, auth, peerKey, queue, hostingState, federationClient, questFiles) {
  if (!auth) return { status: 503, body: { error: "server_unavailable" } };
  const p2p = Boolean(hostingState ? hostingState.p2p : config.p2p?.enabled);
  const dedicated = hostingState ? Boolean(hostingState.dedicated) : config.dedicated !== false;
  const capacity = queue && queue.limit >= 0 ? queue.stats() : undefined;
  const extensions = readExtensionsState(config);
  const role = config.federation?.role ?? "standalone";
  const federation = role === "node" && federationClient
    ? federationClient.publicStatus()
    : role === "central"
      ? {
          role: "central",
          outdated: false,
          sync: { progression: true, playlists: true, friends: true },
          antiCheat: (config.antiCheat?.hitChecks ?? "block") === "block",
          centralBans: true,
        }
      : undefined;
  return { status: 200, headers: { "cache-control": "no-store" }, body: {
    // Version 2: players' PCs run the matches (or hybrid). Version 1: dedicated game server.
    protocol: "xdefiant-revival", protocolVersion: p2p ? 2 : 1, ...(backendVersion && { version: backendVersion }),
    hosting: { dedicated, p2p },
    ...(federation && { federation }),
    ...(extensions && { extensions }),
    collisionImprovements: config.collisionImprovements, name: config.serverName ?? "BattleCat", ...auth.info(),
    ...(capacity && { capacity }),
    ...(questFiles && { questFiles: questFiles.info }),
    ...(config.discordUrl && { discordUrl: config.discordUrl }), ...(config.githubUrl && { githubUrl: config.githubUrl }),
    services: {
      backend: config.publicBackendUrl || "https://127.0.0.1",
      websocket: config.endpoints?.websocketUrl ?? "wss://127.0.0.1:8443/v1/websocket",
      proxyList: config.endpoints?.proxyList ?? "127.0.0.1:11001",
      ...(p2p && { peer: { address: config.endpoints?.peer ?? "127.0.0.1:11007", key: peerKey } }),
    },
  } };
}

export function createRequestHandler({ config, logger, auth, partyService = createPartyService({ auth }), queueService = createQueueService({ maxPlayers: config.maxPlayers ?? -1, activeProfiles: () => auth?.activeGameProfiles?.() ?? new Set() }), hostingState = { dedicated: config.dedicated !== false, p2p: Boolean(config.p2p?.enabled), dedicatedAvailable: config.dedicated !== false, p2pAvailable: Boolean(config.p2p?.enabled) }, federationStore = null, antiExploit = null, federationClient = null, inventory = null,
  rewards = auth && createRewardsTrack({ auth, config, logger }) }) {
  const startedAt = Date.now();
  const peerKey = hostingState.p2pAvailable && config.tlsCert ? certificateKey(config.tlsCert) : undefined;
  const questFiles = createQuestSource(federationClient, logger);
  const newsService = createNewsService(config, logger);
  const avatar = createAvatars({ avatarUrl: profile => auth?.avatarUrl(profile), logger });
  const entityService = createEntityService(auth);
  const sharedInventory = inventory ?? (auth ? createInventory(auth, config) : null);
  const storeService = createStoreService(config, sharedInventory, rewards);
  const battlePassService = rewards ? createBattlePassService(rewards) : () => null;
  const handleFederation = federationStore && antiExploit
    ? createFederationRouter({ config, auth, federationStore, antiExploit, logger, centralVersion: backendVersion, inventory: sharedInventory, rewards })
    : null;

  async function ubiservices(context) {
    const { method, url, headers, body, identity } = context;
    const isConnection = /\/connections(\/|$)/u.test(url.pathname) || url.pathname.includes("/websocket");
    // Delay ordinary replies so frontend startup tasks do not restart within one frame and
    // spin; notification acknowledgements must be immediate or the SDK abandons them.
    if (!isConnection && config.responseLatencyMs > 0) await new Promise((resolve) => setTimeout(resolve, config.responseLatencyMs));
    const result = newsService.match(method, url, headers, identity) ??
      partyService(method, url, identity?.userId, body, identity?.appBuildId) ??
      entityService(method, url, identity, body) ??
      storeService(method, url, identity) ??
      battlePassService(method, url, identity) ??
      await ubiservicesResponse(context, auth, federationClient);
    if (result) return advertisedResponse(result, config.endpoints);
    if (config.discoveryMode) return { status: config.discoveryStatus, body: {} };
    return { status: 404, body: { error: "route_not_found", path: url.pathname } };
  }

  async function route(request, url, method, requestId) {
    const headers = request.headers;
    if (url.pathname === "/revival/v1/server") {
      await readBody(request, Math.min(config.maxBodyBytes, AUTH_BODY_LIMIT));
      return method === "GET" ? discovery(config, auth, peerKey, queueService, hostingState, federationClient, questFiles())
        : { status: 405, headers: { allow: "GET" }, body: { error: "method_not_allowed" } };
    }
    if (url.pathname === "/revival/v1/quest-files") {
      await readBody(request, Math.min(config.maxBodyBytes, AUTH_BODY_LIMIT));
      if (method !== "GET") return { status: 405, headers: { allow: "GET" }, body: { error: "method_not_allowed" } };
      const files = questFiles();
      if (!files) return { status: 404, body: { error: "no_quests" } };
      return { status: 200, headers: { "content-type": "application/json; charset=utf-8", "cache-control": "no-store" }, body: files.body };
    }
    if (url.pathname.startsWith("/revival/v1/queue/")) {
      await readBody(request, Math.min(config.maxBodyBytes, AUTH_BODY_LIMIT));
      if (!auth) return { status: 503, body: { error: "authentication_unavailable" } };
      const match = /^Bearer ([A-Za-z0-9._-]+)$/u.exec(headers.authorization ?? "");
      if (!match) throw new AuthError(401, "invalid_session", "Please sign in.");
      const { user } = auth.session(match[1]);
      if (url.pathname === "/revival/v1/queue/join" && method === "POST")
        return { status: 200, headers: { "cache-control": "no-store" }, body: queueService.join(user.id) };
      if (url.pathname === "/revival/v1/queue/status" && method === "GET")
        return { status: 200, headers: { "cache-control": "no-store" }, body: queueService.status(user.id) };
      if (url.pathname === "/revival/v1/queue/leave" && method === "DELETE")
        return { status: 200, headers: { "cache-control": "no-store" }, body: queueService.leave(user.id) };
      return { status: 405, headers: { "cache-control": "no-store" }, body: { error: "method_not_allowed" } };
    }
    if (isAuthPath(url.pathname)) {
      const body = await readBody(request, Math.min(config.maxBodyBytes, AUTH_BODY_LIMIT));
      const result = await handleAuthRequest({ method, pathname: url.pathname, headers, body,
        address: request.socket.remoteAddress, auth, queue: queueService, hosting: hostingState, federationStore });
      logger.info("account.request_completed", { requestId, method, path: url.pathname, status: result.status });
      return { ...result, headers: { ...result.headers, "cache-control": "no-store" } };
    }
    if (isFederationPath(url.pathname)) {
      const body = await readBody(request, config.maxBodyBytes);
      if (!handleFederation) return { status: 404, body: { error: "federation_disabled" } };
      const result = await handleFederation({ method, url, headers, body });
      return { ...result, headers: { ...result.headers, "cache-control": "no-store" } };
    }
    if (isSocialPath(url.pathname)) {
      const body = await readBody(request, Math.min(config.maxBodyBytes, AUTH_BODY_LIMIT));
      const result = await handleSocialRequest({ method, url, headers, body, auth, parties: partyService, federationClient });
      return { ...result, headers: { ...result.headers, "cache-control": "no-store" } };
    }
    const gamePath = GAME_PATH.test(url.pathname);
    // Drain the request before replying so WinHTTP does not close during response consumption.
    const body = await readBody(request, config.maxBodyBytes);
    const secret = SESSION_PATH.test(url.pathname) || PRIVATE_GAME_PATH.test(url.pathname);
    logger.info("request.received", {
      requestId, method, path: url.pathname,
      query: secret ? {} : Object.fromEntries(url.searchParams),
      remoteAddress: request.socket.remoteAddress,
      headers: redactHeaders(headers),
      body: secret ? { bytes: body.length } : describeBody(body, config.logRequestBodies),
    });
    if (SESSION_PATH.test(url.pathname)) {
      if (!auth) return { status: 503, body: { error: "authentication_unavailable" } };
      return gameSessionResponse(auth, method, headers, request.socket.remoteAddress);
    }
    if (method === "GET" && url.pathname === "/healthz")
      return { status: 200, body: { status: "ok", service: "battlecat-backend",
        federationRole: config.federation?.role ?? "standalone",
        mongoConnected: Boolean(federationStore?.mongoEnabled),
        redisConnected: Boolean(federationStore?.redisEnabled),
        uptimeSeconds: Math.floor((Date.now() - startedAt) / 1000) } };
    if (method === "GET" && url.pathname === "/readyz") return { status: 200, body: { status: "ready" } };
    if (method === "GET" && String(headers.host ?? headers[":authority"] ?? "").startsWith("avatars.ubisoft.com") && url.pathname.endsWith(".png")) {
      const { type, body: picture } = await avatar(url.pathname);
      return { status: 200, body: picture, headers: { "content-type": type, "cache-control": "public, max-age=300" } };
    }
    const identity = auth && gamePath && headers.authorization ? auth.gameIdentity(gameToken(headers)) : undefined;
    return ubiservices({ method, url, headers, body, identity });
  }

  return async function handleRequest(request, response) {
    const rawId = request.headers["x-request-id"]?.toString() ?? "";
    const requestId = /^[\x21-\x7e]{1,128}$/u.test(rawId) ? rawId : randomUUID();
    const started = process.hrtime.bigint();
    const method = (request.method ?? "GET").toUpperCase();
    const safeWrite = (status, body, headers) => {
      if (!response.headersSent && !response.destroyed && !response.writableEnded) {
        return write(response, status, body, headers);
      }
      return null;
    };
    let url;
    try {
      url = new URL(request.url ?? "/", "https://local.invalid");
      if (!response.headersSent && !response.destroyed) response.setHeader("x-request-id", requestId);
    } catch {
      safeWrite(400, { error: "bad_request", requestId });
      logger.warn("request.rejected", { requestId, method, reason: "invalid_url" });
      return;
    }
    const fields = { requestId, method, path: url.pathname };

    // finish means handed to Node's transport, not received or accepted by the client.
    let finished = false;
    response.on("finish", () => {
      finished = true;
      logger.info("response.flushed", { ...fields, status: response.statusCode });
    });
    response.on("close", () => {
      const rstCode = response.stream?.rstCode;
      if (!finished) logger.warn("response.client_dropped", { ...fields, rstCode });
      else if (rstCode) logger.warn("response.reset_after_finish", { ...fields, rstCode });
    });
    logger.info("request.started", { ...fields, headers: redactHeaders(request.headers) });
    request.on("aborted", () => logger.warn("request.aborted", { ...fields, complete: request.complete }));
    request.on("error", (error) => logger.warn("request.stream_error", { ...fields, code: error.code, message: error.message }));

    try {
      const result = await route(request, url, method, requestId);
      const written = safeWrite(result.status, result.body, result.headers);
      if (written === null) return;
      const secret = SESSION_PATH.test(url.pathname) || isAuthPath(url.pathname) || isSocialPath(url.pathname) ||
        PRIVATE_GAME_PATH.test(url.pathname);
      logger.info("request.completed", {
        ...fields,
        status: response.statusCode,
        durationMs: Number(process.hrtime.bigint() - started) / 1_000_000,
        response: {
          bytes: written.length,
          ...(Buffer.isBuffer(written) ? { sha256: createHash("sha256").update(written).digest("hex") }
            : config.logResponseBodies && !secret && written ? { text: written } : {}),
        },
      });
    } catch (error) {
      if (error instanceof AuthError) {
        safeWrite(error.status, { error: error.code, message: error.message }, {
          ...(error.retryAfter ? { "retry-after": String(error.retryAfter) } : {}),
          ...(isAuthPath(url.pathname) || isSocialPath(url.pathname) ? { "cache-control": "no-store" } : {}),
        });
        logger.warn("account.request_rejected", { requestId, status: error.status, reason: error.code });
        return;
      }
      if (error instanceof RequestTooLargeError) {
        safeWrite(413, { error: "request_too_large", requestId });
        logger.warn("request.rejected", { requestId, reason: error.message });
        return;
      }
      logger.error("request.failed", { requestId, name: error?.name, message: error?.message });
      if (!safeWrite(500, { error: "internal_error", requestId })) response.destroy();
    }
  };
}
