"use strict";
// Every proxy port starts with a proof of work in the clear, then upgrades to TLS.
// Challenge: opcode 1 with difficulty and 32 random bytes. Solution: opcode 1, tag 0 and
// four bytes such that SHA-256(challenge || solution) starts with `difficulty` zero bits.
// Verdict: opcode 0 with a success byte.
const crypto = require("node:crypto");
const fs = require("node:fs");
const net = require("node:net");
const path = require("node:path");
const tls = require("node:tls");
const { Reader, varint, packet } = require("./wire.cjs");

const DIFFICULTY = 1;
const IDLE_TIMEOUT_MS = 30000;

function createSecureContext(certDirectory) {
  return tls.createSecureContext({
    cert: fs.readFileSync(path.join(certDirectory, "proxy-server.pem")),
    key: fs.readFileSync(path.join(certDirectory, "proxy-server-key.pem")),
    minVersion: "TLSv1.2",
    ciphers: "ECDHE-ECDSA-AES256-GCM-SHA384",
    ecdhCurve: "prime256v1",
  });
}

function leadingZeroBits(digest) {
  let bits = 0;
  for (const byte of digest) {
    if (byte !== 0) return bits + Math.clz32(byte) - 24;
    bits += 8;
  }
  return bits;
}

function solves(challenge, solution, difficulty = DIFFICULTY) {
  return leadingZeroBits(crypto.createHash("sha256").update(challenge).update(solution).digest()) >= difficulty;
}

function listen({ port, host, secureContext, connections, maxConnections, log, onSecure }) {
  const server = net.createServer((socket) => {
    const peer = { port, remoteAddress: socket.remoteAddress, remotePort: socket.remotePort };
    log("connection-accepted", peer);
    if (connections.size >= maxConnections) {
      log("connection-limit", peer);
      socket.destroy();
      return;
    }
    connections.add(socket);
    socket.setKeepAlive(true, 15_000);
    socket.setTimeout(IDLE_TIMEOUT_MS, () => socket.destroy());
    socket.on("close", () => connections.delete(socket));
    socket.on("error", (error) => log("socket-error", { ...peer, code: error.code }));

    const challenge = crypto.randomBytes(32);
    socket.write(packet(1, Buffer.concat([varint(DIFFICULTY), varint(challenge.length), challenge])));
    log("pow-challenge", { ...peer, difficulty: DIFFICULTY });
    let pending = Buffer.alloc(0);
    const readSolution = (data) => {
      pending = Buffer.concat([pending, data]);
      const reader = new Reader(pending);
      let header;
      try {
        header = reader.number(128);
      } catch (error) {
        if (error.message !== "Truncated integer") socket.destroy();
        return;
      }
      const length = Math.floor(header / 2);
      if (pending.length - reader.offset < length) return;
      const solution = reader.bytes(length);
      log("pow-response", { port, bytes: solution.length, hex: solution.toString("hex") });
      const valid = solution.length === 7 && solution[0] === 1 && solution[1] === 0 && solution[2] === 4 &&
        solves(challenge, solution.subarray(3));
      log("pow-verified", { ...peer, valid });
      if (!valid) {
        socket.destroy();
        return;
      }
      socket.removeListener("data", readSolution);
      socket.write(packet(0, Buffer.from([1])));
      const remainder = pending.subarray(reader.offset);
      if (remainder.length) socket.unshift(remainder);
      const secured = new tls.TLSSocket(socket, { isServer: true, secureContext });
      secured.on("secure", () => onSecure(secured));
      secured.on("error", (error) => log("tls-error", { ...peer, code: error.code, message: error.message }));
    };
    socket.on("data", readSolution);
  });
  server.on("error", (error) => {
    log("server-error", { port, message: error.message });
    process.exitCode = 1;
  });
  server.listen(port, host, () => log("listening", { port }));
  return server;
}

module.exports = { createSecureContext, listen, solves };
