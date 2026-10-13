import { createHash, randomUUID } from "node:crypto";
import { redactHeaders } from "./logger.js";
import { matchDynamic } from "./handlers.js";
import { createPartyService } from "./parties.js";
import { AuthError } from "./auth/service.js";
import { handleAuthRequest, isAuthPath } from "./auth/routes.js";
import { advertisedResponse } from "./endpoints.js";
import { gameToken, gameSessionResponse } from "./auth/game-routes.js";
import { createNewsService } from "./news.js";

class RequestTooLargeError extends Error {
  constructor(limit) {
    super(`Request body exceeds ${limit} bytes`);
    this.name = "RequestTooLargeError";
    this.limit = limit;
  }
}

function writeJson(response, status, body, headers = {}) {
  const text = body === null || body === undefined ? "" : JSON.stringify(body);
  const payload = Buffer.from(text, "utf8");
  const finalHeaders = {
    "content-length": payload.length,
    "content-type": "application/json; charset=utf-8",
    expires: "-1",
    "ubi-forwarded-by": "ue1-p-us-public-nginx-local",
    "ubi-transactionid": randomUUID(),
    "strict-transport-security": "max-age=63072000",
    "x-frame-options": "DENY",
    "x-content-type-options": "nosniff",
    ...headers,
  };
  if (payload.length === 0) delete finalHeaders["content-type"];
  response.writeHead(status, finalHeaders);
  response.end(payload);
  return text;
}

function writeBinary(response, status, payload, headers = {}) {
  const finalHeaders = {
    "content-length": payload.length,
    expires: "-1",
    "ubi-forwarded-by": "ue1-p-us-public-nginx-local",
    "ubi-transactionid": randomUUID(),
    "strict-transport-security": "max-age=63072000",
    "x-frame-options": "DENY",
    "x-content-type-options": "nosniff",
    ...headers,
  };
  response.writeHead(status, finalHeaders);
  response.end(payload);
  return payload;
}

// Avatar requests need valid image bytes; discovery JSON fails the client task.
const PLACEHOLDER_AVATAR_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL7WQAAAABJRU5ErkJggg==",
  "base64",
);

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

function bodyDescription(buffer, includeBody) {
  const result = {
    bytes: buffer.length,
    sha256: createHash("sha256").update(buffer).digest("hex"),
  };
  if (includeBody && buffer.length > 0) result.text = buffer.toString("utf8");
  return result;
}

export function createRequestHandler({ config, routes, logger, auth }) {
  const startedAt = Date.now();
  const partyService = createPartyService();
  const newsService = createNewsService(config, logger);

  // SKIP_PATHS excludes diagnostic routes only, never login-critical endpoints.
  const skipPaths = (process.env.SKIP_PATHS || "")
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  if (skipPaths.length > 0) {
    logger.info("bisect.skip_paths_active", { skipPaths });
  }

  return async function handleRequest(request, response) {
    const requestId = request.headers["x-request-id"]?.toString() ?? randomUUID();
    const started = process.hrtime.bigint();
    const url = new URL(request.url ?? "/", "https://local.invalid");
    const method = (request.method ?? "GET").toUpperCase();
    const sessionPath = /^\/v[23]\/profiles\/sessions$/u.test(url.pathname);
    const secretBody = sessionPath || /\/accessTokens$/u.test(url.pathname);

    response.setHeader("x-request-id", requestId);

    // finish means handed to Node's transport, not received or accepted by the client.
    let responseFinished = false;
    response.on("finish", () => {
      responseFinished = true;
      logger.info("response.flushed", {
        requestId,
        method,
        path: url.pathname,
        status: response.statusCode,
      });
    });
    response.on("close", () => {
      const rstCode = response.stream?.rstCode;
      if (!responseFinished) {
        logger.warn("response.client_dropped", {
          requestId,
          method,
          path: url.pathname,
          rstCode,
        });
      } else if (rstCode) {
        logger.warn("response.reset_after_finish", {
          requestId,
          method,
          path: url.pathname,
          rstCode,
        });
      }
    });

    logger.info("request.started", {
      requestId,
      method,
      path: url.pathname,
      headers: redactHeaders(request.headers),
    });
    request.on("aborted", () => {
      logger.warn("request.aborted", {
        requestId,
        method,
        path: url.pathname,
        complete: request.complete,
      });
    });
    request.on("error", (error) => {
      logger.warn("request.stream_error", {
        requestId,
        method,
        path: url.pathname,
        code: error.code,
        message: error.message,
      });
    });

    try {
      if (url.pathname === "/revival/v1/server") {
        await readBody(request, Math.min(config.maxBodyBytes, 8192));
        if (method !== "GET") writeJson(response, 405, { error: "method_not_allowed" }, { allow: "GET" });
        else if (!auth) writeJson(response, 503, { error: "server_unavailable" });
        else writeJson(response, 200, { protocol: "xdefiant-revival", protocolVersion: 1,
          name: config.serverName ?? "XDefiant Revival", ...auth.info(),
          gameClientReady: auth.mode === "open",
          services: { backend: config.publicBackendUrl || "https://127.0.0.1",
            websocket: config.endpoints?.websocketUrl ?? "wss://127.0.0.1:8443/v1/websocket",
            proxyList: config.endpoints?.proxyList ?? "127.0.0.1:11001" } }, { "cache-control": "no-store" });
        return;
      }
      if (isAuthPath(url.pathname)) {
        const body = await readBody(request, Math.min(config.maxBodyBytes, 8192));
        const result = await handleAuthRequest({ method, pathname: url.pathname, headers: request.headers,
          body, address: request.socket.remoteAddress, auth });
        writeJson(response, result.status, result.body, { ...result.headers, "cache-control": "no-store" });
        logger.info("account.request_completed", { requestId, method, path: url.pathname, status: result.status });
        return;
      }
      if (auth?.mode === "accounts" && /^\/v\d+\//u.test(url.pathname)) {
        await readBody(request, config.maxBodyBytes);
        writeJson(response, 503, { error: "account_client_pending",
          message: "Protected game access requires the upcoming client integration." });
        return;
      }
      if (auth && sessionPath) {
        await readBody(request, config.maxBodyBytes);
        const result = gameSessionResponse(auth, method, request.headers, request.socket.remoteAddress);
        writeJson(response, result.status, result.body, result.headers);
        return;
      }
      const identity = auth && request.headers.authorization && /^\/v\d+\//u.test(url.pathname)
        ? auth.gameIdentity(gameToken(request.headers)) : undefined;
      // Drain the request before replying so WinHTTP does not close during response consumption.
      if (
        method === "POST" &&
        sessionPath
      ) {
        const body = await readBody(request, config.maxBodyBytes);
        const dynamic = advertisedResponse(matchDynamic(method, url, request.headers,
          { clientIp: request.socket.remoteAddress, identity }), config.endpoints);
        if (config.diagnosticSessionDelayMs > 0) {
          logger.info("diagnostic.session_delay_started", {
            requestId,
            delayMs: config.diagnosticSessionDelayMs,
          });
          await new Promise((resolve) => setTimeout(resolve, config.diagnosticSessionDelayMs));
          if (response.destroyed) {
            logger.warn("diagnostic.session_closed_before_reply", {
              requestId,
              delayMs: config.diagnosticSessionDelayMs,
              elapsedMs: Number(process.hrtime.bigint() - started) / 1_000_000,
            });
            return;
          }
        }
        const responseText = writeJson(
          response,
          dynamic.status,
          dynamic.body,
          dynamic.headers,
        );
        logger.info("request.completed", {
          requestId,
          method,
          path: url.pathname,
          status: response.statusCode,
          durationMs: Number(process.hrtime.bigint() - started) / 1_000_000,
          bodyRead: true,
          response: {
            bytes: Buffer.byteLength(responseText, "utf8"),
          },
        });
        return;
      }

      const body = await readBody(request, config.maxBodyBytes);
      logger.info("request.received", {
        requestId,
        method,
        path: url.pathname,
        query: sessionPath ? {} : Object.fromEntries(url.searchParams),
        remoteAddress: request.socket.remoteAddress,
        headers: redactHeaders(request.headers),
        body: secretBody ? { bytes: body.length } : bodyDescription(body, config.logRequestBodies),
      });

      let responseText = "";
      if (method === "GET" && url.pathname === "/healthz") {
        responseText = writeJson(response, 200, {
          status: "ok",
          service: "xdefiant-revival-backend",
          uptimeSeconds: Math.floor((Date.now() - startedAt) / 1000),
        });
      } else if (method === "GET" && url.pathname === "/readyz") {
        responseText = writeJson(response, 200, { status: "ready" });
      } else if (skipPaths.some((s) => url.pathname.includes(s))) {
        responseText = writeJson(response, 404, { error: "skipped_for_bisect", path: url.pathname });
        logger.info("bisect.skipped", { requestId, method, path: url.pathname });
      } else if (
        method === "GET" &&
        String(request.headers.host ?? "").startsWith("avatars.ubisoft.com") &&
        url.pathname.endsWith(".png")
      ) {
        writeBinary(response, 200, PLACEHOLDER_AVATAR_PNG, {
          "content-type": "image/png",
          "cache-control": "public, max-age=300",
        });
        responseText = "<placeholder-avatar-png>";
      } else {
        // Delay ordinary replies to prevent frontend spin. Notification ACKs must be immediate
        // or the SDK abandons their future before the connection becomes established.
        const isConnectionPath = /\/connections(\/|$)/u.test(url.pathname) ||
          url.pathname.includes("/websocket");
        const latency = isConnectionPath ? 0 : (config.responseLatencyMs ?? 0);
        if (latency > 0) await new Promise((resolve) => setTimeout(resolve, latency));
        const route = routes.get(`${method} ${url.pathname}`);
        const dynamic = route ? null : advertisedResponse(matchDynamic(method, url, request.headers,
          { body, partyService, newsService, clientIp: request.socket.remoteAddress, identity }), config.endpoints);
        if (route) {
          responseText = writeJson(response, route.status, route.body ?? {}, route.headers);
        } else if (dynamic) {
          responseText = (Buffer.isBuffer(dynamic.body) ? writeBinary : writeJson)(
            response,
            dynamic.status,
            dynamic.body,
            dynamic.headers,
          );
        } else if (config.discoveryMode) {
          responseText = writeJson(response, config.discoveryStatus, {});
        } else {
          responseText = writeJson(response, 404, {
            error: "route_not_found",
            requestId,
            method,
            path: url.pathname,
          });
        }
      }

      logger.info("request.completed", {
        requestId,
        method,
        path: url.pathname,
        status: response.statusCode,
        durationMs: Number(process.hrtime.bigint() - started) / 1_000_000,
        response: {
          bytes: Buffer.byteLength(responseText, "utf8"),
          ...(Buffer.isBuffer(responseText)
            ? { sha256: createHash("sha256").update(responseText).digest("hex") }
            : config.logResponseBodies && !secretBody && responseText ? { text: responseText } : {}),
        },
      });
    } catch (error) {
      if (isAuthPath(url.pathname)) response.setHeader("cache-control", "no-store");
      if (error instanceof AuthError) {
        writeJson(response, error.status, { error: error.code, message: error.message },
          error.retryAfter ? { "retry-after": String(error.retryAfter) } : {});
        logger.warn("account.request_rejected", { requestId, status: error.status, reason: error.code });
        return;
      }
      if (error instanceof RequestTooLargeError) {
        writeJson(response, 413, { error: "request_too_large", requestId });
        logger.warn("request.rejected", { requestId, reason: error.message });
        return;
      }

      logger.error("request.failed", {
        requestId,
        name: error?.name,
        message: error?.message,
      });
      if (!response.headersSent) {
        writeJson(response, 500, { error: "internal_error", requestId });
      } else {
        response.destroy();
      }
    }
  };
}
