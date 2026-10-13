import assert from "node:assert/strict";
import tls from "node:tls";
import http2 from "node:http2";
import { test } from "node:test";
import { loadConfig } from "../src/config.js";
import { createBackendServer, listen, close } from "../src/server.js";
import { createWebSocketServer, listenWebSocket, closeWebSocket } from "../src/websocket.js";

const logger = { info() {}, warn() {}, error() {} };
const oldClose = process.env.REVIVAL_TEST_OLD_CLOSE === "1";
// REVIVAL_TEST_OLD_CLOSE=1 reproduces the old teardown failure on the same TLS transports.
const closeRest = oldClose ? async (server) => {
  if (server.listening) await new Promise((resolve) => server.close(resolve));
} : close;
const closeWs = oldClose ? async (server) => {
  if (server.listening) await new Promise((resolve) => server.close(resolve));
} : closeWebSocket;
const deadline = (promise, ms = 600) => {
  let timer;
  return Promise.race([promise, new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("shutdown did not finish within deadline")), ms);
  })]).finally(() => clearTimeout(timer));
};

async function upgrade(server, trailing = Buffer.alloc(0)) {
  const address = await listenWebSocket(server, { host: "127.0.0.1", port: 0 });
  const socket = tls.connect({ host: "127.0.0.1", port: address.port,
    rejectUnauthorized: false, allowHalfOpen: true });
  socket.on("error", () => {});
  await new Promise((resolve, reject) => {
    socket.once("error", reject);
    socket.once("secureConnect", resolve);
  });
  const headers = Buffer.from([
    "GET /v1/websocket HTTP/1.1", "Host: localhost", "Upgrade: websocket",
    "Connection: Upgrade", "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
    "Sec-WebSocket-Version: 13", "", "",
  ].join("\r\n"));
  const firstData = new Promise((resolve) => socket.once("data", resolve));
  socket.received = Buffer.alloc(0);
  socket.on("data", (chunk) => { socket.received = Buffer.concat([socket.received, chunk]); });
  socket.write(Buffer.concat([headers, trailing]));
  await firstData;
  return socket;
}

test("WebSocket shutdown closes an upgraded client that never replies", { timeout: 3000 }, async () => {
  const server = createWebSocketServer({ config: loadConfig(), logger });
  const socket = await upgrade(server);
  let closing;
  try {
    closing = closeWs(server);
    await deadline(closing);
  } finally {
    socket.destroy();
    await closing;
  }
});

test("HTTP/2 shutdown is bounded with a client holding an unfinished request", { timeout: 3000 }, async () => {
  const server = createBackendServer({ config: loadConfig(), routes: new Map(), logger });
  const address = await listen(server, { host: "127.0.0.1", port: 0 });
  const client = http2.connect(`https://127.0.0.1:${address.port}`, { rejectUnauthorized: false });
  client.on("error", () => {});
  const request = client.request({ ":method": "POST", ":path": "/held-open" }, { endStream: false });
  request.on("error", () => {});
  request.write("unfinished body");
  await new Promise((resolve) => server.once("stream", resolve));
  let closing;
  try {
    closing = closeRest(server, { graceMs: 50 });
    await deadline(closing);
  } finally {
    request.destroy(); client.destroy();
    await closing;
  }
});

test("oversized incomplete WebSocket frames are rejected at their header", { timeout: 3000 }, async () => {
  const events = [];
  const server = createWebSocketServer({ config: loadConfig({ maxWebSocketFrameBytes: 128 }),
    logger: { ...logger, warn(event, fields) { events.push({ event, fields }); } } });
  const socket = await upgrade(server);
  try {
    const closed = new Promise((resolve) => socket.once("end", resolve));
    // Advertise 64 KiB without a mask/payload to test early rejection.
    socket.write(Buffer.from([0x81, 0xfe, 0xff, 0xff]));
    socket.resume();
    await deadline(closed);
    assert.ok(events.some(({ event }) => event === "ws.frame_rejected"));
  } finally {
    socket.destroy(); await closeWebSocket(server);
  }
});

test("a ping carried in the HTTP upgrade head receives a pong", { timeout: 3000 }, async () => {
  const server = createWebSocketServer({ config: loadConfig(), logger });
  const socket = await upgrade(server, Buffer.from([0x89, 0x80, 1, 2, 3, 4]));
  try {
    const hasPong = () => socket.received.includes(Buffer.from([0x8a, 0x00]));
    const pong = new Promise((resolve) => {
      if (hasPong()) resolve();
      else socket.on("data", () => { if (hasPong()) resolve(); });
    });
    await deadline(pong);
  } finally { socket.destroy(); await closeWebSocket(server); }
});
