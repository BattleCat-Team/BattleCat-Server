"use strict";
// Home routers on one PC, for testing how players reach each other. Start a game's peer program with
// BATTLECAT_P2P_TEST_NAT=127.0.0.1:<port>, and its traffic passes a router of the kind listening there.
// Every PC gets its own router; all of them have the public address 127.0.0.1.
//
//   node tools/nat-simulator.cjs [first port, default 12100]
const dgram = require("node:dgram");

/// A mapping is the public port a router uses for a PC's socket; `perDestination` routers use a new one for
/// every address. `admits` decides about a datagram from an address the PC may have written to before.
const KINDS = Object.freeze({
  open: { admits: () => true },
  cone: { admits: (sent, from) => sent.has(from) },
  symmetric: { perDestination: true, admits: (sent, from) => sent.has(from) },
  // A network that only lets a PC talk to the server.
  strict: { onlyPorts: true, admits: (sent, from) => sent.has(from) },
});
const IDLE_MS = 30_000;
const PREFIX = 6;

function bind(port = 0) {
  const socket = dgram.createSocket("udp4");
  return new Promise((resolve, reject) => {
    socket.once("error", reject);
    socket.bind(port, "127.0.0.1", () => {
      socket.removeListener("error", reject);
      // Windows reports an earlier datagram to a closed port as an error.
      socket.on("error", () => {});
      resolve(socket);
    });
  });
}

/// One listening port per kind of router. `serverPorts` are the only ones a strict network reaches;
/// `lose(kind)` may drop a datagram.
async function startRouters({ ports = {}, serverPorts = [], delayMs = 0, lose = () => false } = {}) {
  const sockets = [], mappings = new Map(), listening = {};
  for (const [kind, rules] of Object.entries(KINDS)) {
    const inside = await bind(ports[kind] ?? 0);
    sockets.push(inside);
    listening[kind] = inside.address().port;
    inside.on("message", async (message, pc) => {
      if (message.length <= PREFIX || lose(kind)) return;
      const port = message.readUInt16BE(4), host = message.subarray(0, 4).join("."), to = `${host}:${port}`;
      if (rules.onlyPorts && !serverPorts.includes(port)) return;
      const key = `${kind} ${pc.port}${rules.perDestination ? ` ${to}` : ""}`;
      let mapping = mappings.get(key);
      if (!mapping) {
        mapping = { sent: new Set(), socket: bind(), used: Date.now() };
        mappings.set(key, mapping);
        mapping.socket = mapping.socket.then(socket => {
          socket.on("message", (data, from) => {
            if (lose(kind) || !rules.admits(mapping.sent, `${from.address}:${from.port}`)) return;
            mapping.used = Date.now();
            const header = Buffer.from([...from.address.split(".").map(Number), from.port >> 8, from.port & 255]);
            setTimeout(() => inside.send(Buffer.concat([header, data]), pc.port, pc.address), delayMs);
          });
          return socket;
        });
      }
      mapping.sent.add(to);
      mapping.used = Date.now();
      (await mapping.socket).send(message.subarray(PREFIX), port, host);
    });
  }
  const timer = setInterval(() => {
    for (const [key, mapping] of mappings) {
      if (Date.now() - mapping.used < IDLE_MS) continue;
      mappings.delete(key);
      mapping.socket.then(socket => socket.close());
    }
  }, 5000).unref();
  return { ports: listening, mappings, async close() {
    clearInterval(timer);
    for (const socket of sockets) socket.close();
    for (const { socket } of mappings.values()) (await socket).close();
  } };
}

module.exports = { startRouters, KINDS };

if (require.main === module) {
  const first = Number(process.argv[2] ?? 12100);
  startRouters({ ports: Object.fromEntries(Object.keys(KINDS).map((kind, index) => [kind, first + index])),
    serverPorts: (process.env.SERVER_PORTS ?? "11007,11008").split(",").map(Number) })
    .then(({ ports }) => console.log(Object.entries(ports).map(([kind, port]) => `${kind}: 127.0.0.1:${port}`).join("\n")));
}
