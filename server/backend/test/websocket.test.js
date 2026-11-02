import assert from "node:assert/strict";
import tls from "node:tls";
import { test } from "node:test";
import { loadConfig } from "../src/config.js";
import { closeWebSocket, createWebSocketServer, listenWebSocket } from "../src/websocket.js";

for (const publicBackendUrl of ["https://community.example", "https://192.0.2.10"]) {
  test(`notification handshake on ${publicBackendUrl} retains the launcher-routed HTTPS callback`, { timeout: 4000 }, async () => {
    const events = [];
    const logger = {
      info(event, fields) { events.push({ event, fields }); },
      warn(event, fields) { events.push({ event, fields }); },
    };
    const server = createWebSocketServer({ config: loadConfig({ publicBackendUrl,
      publicWebSocketUrl: "wss://notifications.example:9444" }), logger });
    let socket;
    try {
      const address = await listenWebSocket(server, { host: "127.0.0.1", port: 0 });
      const { payload, headers } = await new Promise((resolve, reject) => {
        let received = Buffer.alloc(0);
        socket = tls.connect({
          host: "127.0.0.1",
          port: address.port,
          rejectUnauthorized: false,
        }, () => {
          socket.write([
            "GET /v1/websocket HTTP/1.1",
            "Host: public-ubiservices.ubi.com",
            "Upgrade: websocket",
            "Connection: Upgrade",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
            "Sec-WebSocket-Version: 13",
            "",
            "",
          ].join("\r\n"));
        });
        socket.on("error", reject);
        socket.on("data", (chunk) => {
          received = Buffer.concat([received, chunk]);
          const headerEnd = received.indexOf("\r\n\r\n");
          if (headerEnd < 0) return;
          assert.match(received.subarray(0, headerEnd).toString(), /^HTTP\/1\.1 101 Switching Protocols/u);
          const frame = received.subarray(headerEnd + 4);
          if (frame.length < 2) return;
          assert.equal(frame[0], 0x81);
          assert.equal(frame[1] & 0x80, 0, "server frames must not be masked");
          let length = frame[1] & 0x7f;
          let offset = 2;
          if (length === 126) {
            if (frame.length < 4) return;
            length = frame.readUInt16BE(2);
            offset = 4;
          }
          if (frame.length < offset + length) return;
          resolve({ payload: JSON.parse(frame.subarray(offset, offset + length).toString("utf8")),
            headers: received.subarray(0, headerEnd).toString("utf8") });
        });
      });
      assert.equal(payload.notificationType, "US_CONNECTION_ESTABLISHED");
      assert.equal(typeof payload.content, "object");
      assert.equal(typeof payload.content.connectionId, "string");
      assert.equal(typeof payload.content.contactUrl, "string");
      assert.ok(payload.content.contactUrl.includes(payload.content.connectionId));
      assert.equal(payload.content.contactUrl, `https://public-ubiservices.ubi.com/v3/profiles/connections/${payload.content.connectionId}`);
      assert.ok(headers.split("\r\n").includes(`contactUrl: ${payload.content.contactUrl}`));
      assert.ok(headers.split("\r\n").includes("websocketHost: wss://notifications.example:9444/v1/websocket"));
      assert.equal(payload.content.websocketHost, "wss://notifications.example:9444/v1/websocket");
      assert.match(payload.datePosted, /\.\d{7}Z$/u);
      assert.ok(events.some(({ event }) => event === "ws.sent_connection_established"));
    } finally {
      socket?.destroy();
      await closeWebSocket(server);
    }
  });
}
