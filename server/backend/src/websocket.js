import fs from "node:fs";
import https from "node:https";
import { createHash, randomUUID } from "node:crypto";
import ubi from "./ubi.cjs";
import { NATIVE_BACKEND_ORIGIN } from "./endpoints.js";
import { gameToken } from "./auth/game-routes.js";

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const upgradedSockets = new WeakMap();

function acceptKey(secWebSocketKey) {
  return createHash("sha1").update(secWebSocketKey + WS_GUID).digest("base64");
}

function encodeFrame(opcode, payload = Buffer.alloc(0)) {
  const len = payload.length;
  let header;
  if (len < 126) {
    header = Buffer.from([0x80 | opcode, len]);
  } else if (len < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payload]);
}

function drainFrames(buffer, maxBytes) {
  const frames = [];
  let offset = 0;
  while (offset + 2 <= buffer.length) {
    const b0 = buffer[offset];
    const b1 = buffer[offset + 1];
    const fin = (b0 & 0x80) !== 0;
    const opcode = b0 & 0x0f;
    const masked = (b1 & 0x80) !== 0;
    let len = b1 & 0x7f;
    let cursor = offset + 2;
    if (len === 126) {
      if (cursor + 2 > buffer.length) break;
      len = buffer.readUInt16BE(cursor);
      cursor += 2;
    } else if (len === 127) {
      if (cursor + 8 > buffer.length) break;
      len = Number(buffer.readBigUInt64BE(cursor));
      cursor += 8;
    }
    if (!Number.isSafeInteger(len) || len > maxBytes) {
      throw new Error("WebSocket frame exceeds the configured limit");
    }
    if (!masked || (b0 & 0x70) !== 0 ||
        ![0, 1, 2, 8, 9, 10].includes(opcode) ||
        (opcode >= 8 && (!fin || len > 125))) {
      throw new Error("Invalid WebSocket frame");
    }
    let mask;
    if (masked) {
      if (cursor + 4 > buffer.length) break;
      mask = buffer.subarray(cursor, cursor + 4);
      cursor += 4;
    }
    if (cursor + len > buffer.length) break;
    let payload = buffer.subarray(cursor, cursor + len);
    if (masked) {
      const out = Buffer.allocUnsafe(len);
      for (let i = 0; i < len; i++) out[i] = payload[i] ^ mask[i & 3];
      payload = out;
    }
    frames.push({ fin, opcode, payload });
    offset = cursor + len;
  }
  return { frames, rest: buffer.subarray(offset) };
}

export function createWebSocketServer({ config, logger, auth }) {
  const server = https.createServer({
    cert: fs.readFileSync(config.tlsCert),
    key: fs.readFileSync(config.tlsKey),
    minVersion: "TLSv1.2",
  });
  const sockets = new Set();
  upgradedSockets.set(server, sockets);
  // Private notifications go only to connections that presented that player's game ticket.
  const players = new Map();
  server.notify = (profileId, notificationType, content, metadata) => {
    for (const send of players.get(profileId) ?? []) send(notificationType, content, metadata);
  };

  server.on("request", (req, res) => {
    res.writeHead(426, { "content-type": "text/plain" });
    res.end("Upgrade Required");
  });

  server.on("upgrade", (req, socket, head) => {
    const key = req.headers["sec-websocket-key"];
    const connId = randomUUID().slice(0, 8);
    if (req.headers.upgrade?.toLowerCase() !== "websocket" || !key) {
      socket.destroy();
      logger.warn("ws.bad_upgrade", { connId, path: req.url });
      return;
    }
    if (sockets.size >= 4096) {
      socket.write("HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\n\r\n");
      socket.destroy();
      return;
    }
    sockets.add(socket);
    socket.once("close", () => sockets.delete(socket));
    // Upgrade response headers supply the ConnectionInfoOwn fields required by the SDK.
    const connectionId = randomUUID();
    const SPACE_ID = ubi.SPACE_ID;
    const WS_HOST = config.endpoints?.websocketUrl ?? "wss://127.0.0.1:8443/v1/websocket";
    const contactUrl = `${NATIVE_BACKEND_ORIGIN}/v3/profiles/connections/${connectionId}`;
    const spaceIds = req.headers["spaceids"] ?? SPACE_ID;
    const notificationTypes = req.headers["notificationtypes"] ?? "US_CONNECTION_ESTABLISHED";
    const stagingSpaceId = req.headers["stagingspaceid"] ?? SPACE_ID;
    const headers = [
      "HTTP/1.1 101 Switching Protocols",
      "Upgrade: websocket",
      "Connection: Upgrade",
      `Sec-WebSocket-Accept: ${acceptKey(key)}`,
      `connectionId: ${connectionId}`,
      `ConnectionId: ${connectionId}`,
      `contactUrl: ${contactUrl}`,
      `websocketHost: ${WS_HOST}`,
      `spaceIds: ${spaceIds}`,
      `SpaceIds: ${spaceIds}`,
      `notificationTypes: ${notificationTypes}`,
      `NotificationTypes: ${notificationTypes}`,
      `stagingSpaceId: ${stagingSpaceId}`,
      `StagingSpaceId: ${stagingSpaceId}`,
    ];
    const proto = req.headers["sec-websocket-protocol"];
    if (proto) headers.push(`Sec-WebSocket-Protocol: ${proto.split(",")[0].trim()}`);
    socket.write(headers.join("\r\n") + "\r\n\r\n");
    logger.info("ws.sent_connection_info", { connId, connectionId, contactUrl });

    logger.info("ws.open", {
      connId,
      url: req.url,
      subprotocol: proto ?? null,
      headers: Object.fromEntries(
        Object.entries(req.headers).map(([k, v]) => [
          k,
          ["authorization", "cookie", "ubi-sessionid", "ubi-ticket"].includes(k) ? "[redacted]" : v,
        ]),
      ),
    });

    let buffered = Buffer.alloc(0);
    const maxBytes = config.maxWebSocketFrameBytes ?? config.maxBodyBytes ?? 1_048_576;
    const send = (opcode, payload) => {
      if (!socket.writable) return;
      if (socket.writableLength > maxBytes) {
        logger.warn("ws.slow_client", { connId });
        socket.destroy();
        return;
      }
      socket.write(encodeFrame(opcode, payload));
    };
    const sendJson = (obj) => send(0x1, Buffer.from(JSON.stringify(obj), "utf8"));

    // content must be a nested ConnectionInfoOwn object, not a parameter-group envelope.
    const iso7 = (ms) => ubi.ubiTime(Date.now() + ms);
    const ubiLocaleCode = req.headers["ubi-localecode"] ?? "en-US";
    const applicationId = req.headers["ubi-appid"] ?? ubi.APP_ID;
    const connectionContent = {
      connectionId,
      contactUrl,
      websocketHost: WS_HOST,
      spaceIds: [spaceIds],
      notificationTypes: [notificationTypes],
      stagingSpaceId,
      ubiLocaleCode,
      applicationId,
      connectionProfileId: connectionId,
      createdAt: iso7(0),
      lastModifiedAt: iso7(0),
      datePosted: iso7(0),
    };
    // Two startup stages consume connection info separately; resend with a new sequence number.
    let seq = 0;
    const notify = (notificationType, content, { sourceProfileId = profileId ?? connectionId, datePosted = iso7(0) } = {}) =>
      sendJson({ sequenceNumber: ++seq, notificationType, sourceApplicationId: applicationId,
        sourceProfileId, spaceId: SPACE_ID, datePosted, content });
    let profileId;
    try { profileId = auth?.gameIdentity(gameToken(req.headers)).userId; }
    catch (error) { logger.warn("ws.unauthenticated", { connId, code: error.code }); }
    if (profileId) players.set(profileId, (players.get(profileId) ?? new Set()).add(notify));
    let establishedCount = 0;
    const pushEstablished = () => {
      if (establishedCount >= 15) { clearInterval(establishedTimer); return; }
      establishedCount += 1;
      notify("US_CONNECTION_ESTABLISHED", connectionContent);
      if (seq <= 3) logger.info("ws.sent_connection_established", { connId, connectionId, seq });
    };
    const initialMessageTimer = setImmediate(pushEstablished);
    const establishedTimer = setInterval(pushEstablished, 1000);

    let missedPongs = 0;
    const pingTimer = setInterval(() => {
      if (missedPongs >= 2) {
        logger.warn("ws.ping_timeout", { connId });
        socket.destroy();
        return;
      }
      missedPongs += 1;
      send(0x9);
    }, 25_000);

    const onData = (chunk) => {
      // Reject oversized frames before retaining their incomplete payload.
      if (buffered.length + chunk.length > maxBytes + 14) {
        logger.warn("ws.frame_rejected", { connId, reason: "buffer limit" });
        socket.destroy();
        return;
      }
      buffered = Buffer.concat([buffered, chunk]);
      let parsed;
      try {
        parsed = drainFrames(buffered, maxBytes);
      } catch (error) {
        logger.warn("ws.frame_rejected", { connId, reason: error.message });
        socket.destroy();
        return;
      }
      const { frames, rest } = parsed;
      buffered = rest;
      for (const frame of frames) {
        if (frame.opcode === 0x8) {
          logger.info("ws.close_frame", { connId });
          send(0x8);
          socket.end();
          break;
        } else if (frame.opcode === 0x9) {
          send(0xa, frame.payload); // pong
        } else if (frame.opcode === 0xa) {
          missedPongs = 0;
        } else if (frame.opcode === 0x1 || frame.opcode === 0x2) {
          const text = frame.payload.toString("utf8");
          logger.info("ws.message", {
            connId,
            opcode: frame.opcode,
            bytes: frame.payload.length,
            text: text.slice(0, 2000),
          });
        }
      }
    };
    socket.on("data", onData);
    if (head.length) onData(head);

    socket.on("close", () => {
      sockets.delete(socket);
      const set = players.get(profileId);
      if (set) {
        set.delete(notify);
        if (set.size === 0) players.delete(profileId);
      }
      buffered = Buffer.alloc(0);
      clearImmediate(initialMessageTimer);
      clearInterval(pingTimer);
      clearInterval(establishedTimer);
      logger.info("ws.closed", { connId });
    });
    socket.on("error", (error) => {
      clearImmediate(initialMessageTimer);
      clearInterval(pingTimer);
      clearInterval(establishedTimer);
      logger.warn("ws.socket_error", { connId, code: error.code, message: error.message });
    });
  });

  server.on("tlsClientError", (error, socket) => {
    logger.warn("ws.tls_error", {
      code: error.code,
      message: error.message,
      remoteAddress: socket?.remoteAddress,
    });
  });

  return server;
}

export async function listenWebSocket(server, { host, port }) {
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

export async function closeWebSocket(server) {
  if (!server.listening) return;
  const sockets = upgradedSockets.get(server) ?? new Set();
  await new Promise((resolve, reject) => {
    const deadline = setTimeout(() => {
      for (const socket of sockets) socket.destroy();
      server.closeAllConnections?.();
    }, 200).unref();
    server.close((error) => {
      clearTimeout(deadline);
      if (error) reject(error); else resolve();
    });
    server.closeIdleConnections?.();
    for (const socket of sockets) socket.end(encodeFrame(0x8));
  });
}
