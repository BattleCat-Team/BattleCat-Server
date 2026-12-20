import { createHash, randomUUID, X509Certificate } from "node:crypto";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { redactHeaders } from "./logger.js";
import { createPartyService } from "./parties.js";
import { AuthError } from "./auth/service.js";
import { handleAuthRequest, isAuthPath } from "./auth/routes.js";
import { advertisedResponse } from "./endpoints.js";
import { gameToken, gameSessionResponse } from "./auth/game-routes.js";
import { createNewsService } from "./news.js";
import { createEntityService } from "./ubiservices/entities.js";
import { createStoreService } from "./ubiservices/store.js";
import { createInventory } from "./inventory.js";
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
const backendVersion = resolveVersion();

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

// Avatar requests need valid image bytes; a JSON reply fails the client task.
const PLACEHOLDER_AVATAR_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL7WQAAAABJRU5ErkJggg==",
  "base64",
);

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

function discovery(config, auth, peerKey) {
  if (!auth) return { status: 503, body: { error: "server_unavailable" } };
  const p2p = Boolean(config.p2p?.enabled);
  return { status: 200, headers: { "cache-control": "no-store" }, body: {
    // Version 2: players' PCs run the matches. Version 1: dedicated game server.
    protocol: "xdefiant-revival", protocolVersion: p2p ? 2 : 1, ...(backendVersion && { version: backendVersion }),
    collisionImprovements: config.collisionImprovements, name: config.serverName ?? "BattleCat", ...auth.info(),
    ...(config.discordUrl && { discordUrl: config.discordUrl }), ...(config.githubUrl && { githubUrl: config.githubUrl }),
    services: {
      backend: config.publicBackendUrl || "https://127.0.0.1",
      websocket: config.endpoints?.websocketUrl ?? "wss://127.0.0.1:8443/v1/websocket",
      proxyList: config.endpoints?.proxyList ?? "127.0.0.1:11001",
      ...(p2p && { peer: { address: config.endpoints?.peer ?? "127.0.0.1:11007", key: peerKey } }),
    },
  } };
}

export function createRequestHandler({ config, logger, auth, partyService = createPartyService({ auth }), federationStore = null, antiExploit = null }) {
  const startedAt = Date.now();
  const peerKey = config.p2p?.enabled && config.tlsCert ? certificateKey(config.tlsCert) : undefined;
  const newsService = createNewsService(config, logger);
  const entityService = createEntityService(auth);
  const storeService = createStoreService(config, auth && createInventory(auth, config));
  const handleFederation = federationStore && antiExploit
    ? createFederationRouter({ config, auth, federationStore, antiExploit, logger })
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
      ubiservicesResponse(context, auth);
    if (result) return advertisedResponse(result, config.endpoints);
    if (config.discoveryMode) return { status: config.discoveryStatus, body: {} };
    return { status: 404, body: { error: "route_not_found", path: url.pathname } };
  }

  async function route(request, url, method, requestId) {
    const headers = request.headers;
    if (url.pathname === "/revival/v1/server") {
      await readBody(request, Math.min(config.maxBodyBytes, AUTH_BODY_LIMIT));
      return method === "GET" ? discovery(config, auth, peerKey)
        : { status: 405, headers: { allow: "GET" }, body: { error: "method_not_allowed" } };
    }
    if (isAuthPath(url.pathname)) {
      const body = await readBody(request, Math.min(config.maxBodyBytes, AUTH_BODY_LIMIT));
      const result = await handleAuthRequest({ method, pathname: url.pathname, headers, body,
        address: request.socket.remoteAddress, auth });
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
      const result = handleSocialRequest({ method, url, headers, body, auth, parties: partyService });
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
    if (method === "GET" && String(headers.host ?? "").startsWith("avatars.ubisoft.com") && url.pathname.endsWith(".png"))
      return { status: 200, body: PLACEHOLDER_AVATAR_PNG,
        headers: { "content-type": "image/png", "cache-control": "public, max-age=300" } };
    const identity = auth && gamePath && headers.authorization ? auth.gameIdentity(gameToken(headers)) : undefined;
    return ubiservices({ method, url, headers, body, identity });
  }

  return async function handleRequest(request, response) {
    const requestId = request.headers["x-request-id"]?.toString() ?? randomUUID();
    const started = process.hrtime.bigint();
    const url = new URL(request.url ?? "/", "https://local.invalid");
    const method = (request.method ?? "GET").toUpperCase();
    const fields = { requestId, method, path: url.pathname };
    response.setHeader("x-request-id", requestId);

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
      const written = write(response, result.status, result.body, result.headers);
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
        write(response, error.status, { error: error.code, message: error.message }, {
          ...(error.retryAfter ? { "retry-after": String(error.retryAfter) } : {}),
          ...(isAuthPath(url.pathname) || isSocialPath(url.pathname) ? { "cache-control": "no-store" } : {}),
        });
        logger.warn("account.request_rejected", { requestId, status: error.status, reason: error.code });
        return;
      }
      if (error instanceof RequestTooLargeError) {
        write(response, 413, { error: "request_too_large", requestId });
        logger.warn("request.rejected", { requestId, reason: error.message });
        return;
      }
      logger.error("request.failed", { requestId, name: error?.name, message: error?.message });
      if (!response.headersSent) write(response, 500, { error: "internal_error", requestId });
      else response.destroy();
    }
  };
}
