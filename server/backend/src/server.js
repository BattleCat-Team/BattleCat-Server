import fs from "node:fs";
import http from "node:http";
import http2 from "node:http2";
import { createRequestHandler } from "./router.js";
const transports = new WeakMap();

function trackTransports(server) {
  const sockets = new Set(), sessions = new Set();
  transports.set(server, { sockets, sessions });
  server.on("connection", (socket) => {
    socket.setKeepAlive(true, 30_000);
    sockets.add(socket);
    socket.once("close", () => sockets.delete(socket));
  });
  server.on("session", (session) => {
    sessions.add(session);
    session.once("close", () => sessions.delete(session));
  });
  return server;
}

export function createBackendServer({ config, logger, auth, partyService, queueService, hostingState, federationStore = null, antiExploit = null, federationClient = null, inventory = null }) {
  const handler = createRequestHandler({ config, logger, auth, partyService, queueService, hostingState, federationStore, antiExploit, federationClient, inventory });

  if (!config.useTls) {
    return trackTransports(http.createServer(handler));
  }

  const server = http2.createSecureServer(
    {
      cert: fs.readFileSync(config.tlsCert),
      key: fs.readFileSync(config.tlsKey),
      minVersion: "TLSv1.2",
      allowHTTP1: true,
      ALPNProtocols: ["h2", "http/1.1"],
    },
    handler,
  );

  server.keepAliveTimeout = 60_000;
  server.headersTimeout = 30_000;

  // A stream reset code does not identify why the SDK rejected the request.
  let h2SessionSeq = 0;
  server.on("session", (session) => {
    const sid = ++h2SessionSeq;
    // Close abandoned HTTP/2 sessions so dropped clients do not leak sockets and memory.
    session.setTimeout(180_000, () => {
      if (!session.destroyed) session.destroy();
    });
    session.on("goaway", (errorCode, lastStreamID, opaqueData) => {
      logger.warn("connection.h2_goaway", {
        sid,
        errorCode,
        lastStreamID,
        opaque: opaqueData ? opaqueData.toString("latin1").slice(0, 80) : null,
      });
    });
    session.on("frameError", (type, code, id) => {
      logger.warn("connection.h2_frame_error", { sid, type, code, streamId: id });
    });
    session.on("close", () => {
      logger.info("connection.h2_close", { sid });
    });
  });

  server.on("sessionError", (error) => {
    logger.warn("connection.h2_session_error", {
      code: error.code,
      message: error.message,
    });
  });
  server.on("streamError", (error) => {
    logger.warn("connection.h2_stream_error", {
      code: error.code,
      message: error.message,
    });
  });
  server.on("clientError", (error, socket) => {
    logger.warn("connection.client_error", {
      code: error.code,
      message: error.message,
      remoteAddress: socket.remoteAddress,
    });
    if (socket.writable) socket.end("HTTP/1.1 400 Bad Request\r\n\r\n");
  });
  server.on("tlsClientError", (error, socket) => {
    logger.warn("connection.tls_error", {
      code: error.code,
      message: error.message,
      remoteAddress: socket?.remoteAddress,
    });
  });

  return trackTransports(server);
}

export async function listen(server, { host, port }) {
  await new Promise((resolve, reject) => {
    const onError = (error) => {
      server.off("listening", onListening);
      reject(error);
    };
    const onListening = () => {
      server.off("error", onError);
      resolve();
    };
    server.once("error", onError);
    server.once("listening", onListening);
    server.listen(port, host);
  });
  return server.address();
}

export async function close(server, { graceMs = 1000 } = {}) {
  if (!server.listening) return;
  const { sockets, sessions } = transports.get(server) ?? { sockets: new Set(), sessions: new Set() };
  await new Promise((resolve, reject) => {
    const deadline = setTimeout(() => {
      for (const session of sessions) session.destroy();
      for (const socket of sockets) socket.destroy();
    }, graceMs).unref();
    server.close((error) => {
      clearTimeout(deadline);
      if (error) reject(error); else resolve();
    });
    server.closeIdleConnections?.();
    for (const session of sessions) session.close();
  });
}
