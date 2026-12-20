"use strict";
// The UDP side of peer-to-peer play: tells players their public address (STUN, on two ports so a player's PC
// can see whether its router maps each destination differently) and forwards the packets of players whose
// routers cannot be connected directly.
const dgram = require("node:dgram");
const { DATA, BIND, HEADER, readBind, boundFrame, stunAnswer } = require("./frames.cjs");

const SOCKET_BUFFER = 4 << 20;
/// A relayed path may burst this many seconds of its rate, e.g. while a world loads.
const BURST_SECONDS = 2;

class Datagrams {
  constructor({ port, host, relay = true, maxRelayed = 32, relayKbit = 1500, log = () => {}, clock = Date.now }) {
    Object.assign(this, { port, host, relay, maxRelayed, log, clock });
    this.bytesPerSecond = relayKbit * 125;
    this.relayed = new Map();
    this.forwardedBytes = 0;
    this.sockets = [];
  }

  async listen() {
    // Both sockets answer STUN; the first also relays. An ephemeral port (tests) has no neighbour to rely on.
    for (const port of [this.port, this.port && this.port + 1]) {
      const socket = dgram.createSocket({ type: "udp4", recvBufferSize: SOCKET_BUFFER, sendBufferSize: SOCKET_BUFFER });
      socket.on("error", error => this.log("peer-datagram-error", { message: error.message }));
      await new Promise((resolve, reject) => {
        socket.once("error", reject);
        socket.bind(port, this.host, () => { socket.off("error", reject); resolve(); });
      });
      const first = !this.sockets.length;
      socket.on("message", (message, from) => this.receive(socket, message, from, first));
      this.sockets.push(socket);
    }
    return this.sockets.map(socket => socket.address().port);
  }

  receive(socket, message, from, relays) {
    if (message[0] === 0) {
      const answer = stunAnswer(message, from);
      if (answer) socket.send(answer, from.port, from.address);
      return;
    }
    if (!relays || message.length < HEADER) return;
    const path = this.relayed.get(message.latin1Slice(1, HEADER));
    if (!path) return;
    if (message[0] === DATA) return this.forward(socket, path, message, from);
    if (message[0] !== BIND) return;
    const bind = readBind(message, path.key);
    // A newer counter is required so a recorded frame cannot move the path to another address.
    if (!bind || bind.counter <= path.sides[bind.role].counter) return;
    path.sides[bind.role] = { counter: bind.counter, address: from.address, port: from.port };
    socket.send(boundFrame(path.id, bind.role), from.port, from.address);
  }

  forward(socket, path, message, from) {
    const role = path.sides.findIndex(side => side.port === from.port && side.address === from.address);
    const target = path.sides[1 - role];
    if (role < 0 || !target?.address) return;
    const now = this.clock(), bucket = path.buckets[role];
    bucket.bytes = Math.min(this.bytesPerSecond * BURST_SECONDS,
      bucket.bytes + (now - bucket.at) / 1000 * this.bytesPerSecond);
    bucket.at = now;
    if (bucket.bytes < message.length) { path.dropped++; return; }
    bucket.bytes -= message.length;
    this.forwardedBytes += message.length;
    path.bytes += message.length;
    socket.send(message, target.port, target.address);
  }

  /// Lets a path use the relay. False when relaying is off or every relay place is taken.
  allow(id, key) {
    const name = id.latin1Slice();
    if (this.relayed.has(name)) return true;
    if (!this.relay || this.relayed.size >= this.maxRelayed) return false;
    const at = this.clock(), bytes = this.bytesPerSecond * BURST_SECONDS;
    this.relayed.set(name, { id, key, sides: [{ counter: -1n }, { counter: -1n }], bytes: 0, dropped: 0,
      buckets: [{ at, bytes }, { at, bytes }] });
    return true;
  }

  revoke(id) {
    const name = id.latin1Slice(), path = this.relayed.get(name);
    if (!path) return;
    this.relayed.delete(name);
    this.log("peer-relay-ended", { path: id.toString("hex"), bytes: path.bytes, dropped: path.dropped });
  }

  snapshot() { return { relay: this.relay, relayed: this.relayed.size, maxRelayed: this.maxRelayed, forwardedBytes: this.forwardedBytes }; }

  close() { return Promise.all(this.sockets.map(socket => new Promise(resolve => socket.close(resolve)))); }
}

module.exports = { Datagrams };
