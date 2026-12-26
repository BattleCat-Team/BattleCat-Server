"use strict";
// Tracks active regional dedicated gameserver nodes reported to Central Backend.
const net = require("node:net");

const TIMEOUT_MS = 4000;
const MAX_ANSWER = 262_144;

function askBackend(address, line) {
  const sep = address.lastIndexOf(":");
  const host = address.slice(0, sep).replace(/^\[(::1)\]$/u, "$1");
  const port = Number(address.slice(sep + 1));
  return new Promise((resolve, reject) => {
    const socket = net.connect(port, host, () => socket.write(`${line}\n`));
    const chunks = [];
    let bytes = 0;
    const fail = (message) => { socket.destroy(); reject(Error(message)); };
    socket.setTimeout(TIMEOUT_MS, () => fail("Backend console timed out"));
    socket.on("error", () => fail("Backend console unavailable"));
    socket.on("close", () => reject(Error("Backend console closed")));
    socket.on("data", (chunk) => {
      chunks.push(chunk);
      bytes += chunk.length;
      if (bytes > MAX_ANSWER) return fail("Backend console reply too large");
      if (chunk.at(-1) !== 10) return;
      const raw = Buffer.concat(chunks).toString("utf8").trimEnd();
      const space = raw.indexOf(" ");
      socket.destroy();
      if (raw.slice(0, space) === "ok") resolve(JSON.parse(raw.slice(space + 1)));
      else reject(Error(raw.slice(space + 1) || "Backend console error"));
    });
  });
}

class RegionalNodes {
  constructor({ backendConsole, ask = null, log = () => {} }) {
    this.backendConsole = backendConsole;
    this.ask = ask ?? ((line) => askBackend(this.backendConsole, line));
    this.log = log;
    this.nodes = [];
    this.timer = null;
  }

  async refresh() {
    const list = await this.ask("node-active");
    if (Array.isArray(list)) this.nodes = list;
    return this.nodes;
  }

  start(intervalMs = 10_000) {
    const tick = () => {
      this.refresh().catch((error) => this.log("regional-nodes-refresh-error", { message: error.message }));
    };
    tick();
    this.timer = setInterval(tick, intervalMs);
    this.timer.unref();
  }

  close() {
    if (this.timer) {
      clearInterval(this.timer);
      this.timer = null;
    }
  }

  /// Selects the least-loaded active regional node serving `build` in `region` (case-insensitive).
  endpointFor(region, build) {
    const want = String(region ?? "").trim().toLowerCase();
    if (!want) return null;
    const candidates = this.nodes
      .filter((n) => n.status === "active" && n.publicAddress && String(n.region ?? "").trim().toLowerCase() === want)
      .filter((n) => Number.isInteger(Number(n.gamePorts?.[build])) && Number(n.gamePorts[build]) > 0)
      .sort((a, b) => (a.players ?? 0) - (b.players ?? 0));
    const chosen = candidates[0];
    if (!chosen) return null;
    return {
      host: chosen.publicAddress,
      port: Number(chosen.gamePorts[build]),
      nodeId: chosen.id,
      nodeName: chosen.name,
      region: chosen.region,
    };
  }

  snapshot() {
    return this.nodes.map((n) => ({
      id: n.id,
      name: n.name,
      region: n.region,
      publicAddress: n.publicAddress,
      gamePorts: n.gamePorts,
      players: n.players,
      lastSeenAt: n.lastSeenAt,
    }));
  }
}

module.exports = { RegionalNodes };
