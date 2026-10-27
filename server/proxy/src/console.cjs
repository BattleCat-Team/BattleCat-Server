"use strict";
// Loopback console for the game server and the panel: one command per line, answered with
// `ok <json>` or `error <message>`, like the game server's and the backend's consoles.
const net = require("node:net");
const { returnToMenu } = require("./services/group.cjs");

const HELP = [
  "help",
  "menu <profile>: sends the player from their Practice world back to the menu",
];
const MAX_LINE = 1024;

/// `address`: host:port on the loopback interface.
function createConsole({ address, state, settings, log }) {
  const separator = address.lastIndexOf(":");
  const host = address.slice(0, separator), port = Number(address.slice(separator + 1));
  if (!["127.0.0.1", "::1"].includes(host) || !Number.isInteger(port) || port < 1 || port > 65535)
    throw Error("XD_PROXY_CONSOLE must be a loopback host:port");

  function run(line) {
    const [verb, ...args] = line.trim().split(/\s+/u);
    if (verb === "help" && !args.length) return HELP;
    if (verb === "menu" && args.length === 1) {
      const result = returnToMenu(args[0], { matches: state.matches, groupChannels: state.groupChannels,
        gameServer: settings.gameServer });
      log("console-menu", { profile: args[0], ...result });
      return result;
    }
    throw Error(`unknown command ${JSON.stringify(line.trim())}; see help`);
  }

  const server = net.createServer((socket) => {
    let buffer = "";
    socket.setEncoding("utf8");
    socket.on("error", () => socket.destroy());
    socket.on("data", (chunk) => {
      buffer += chunk;
      for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
        const line = buffer.slice(0, end);
        buffer = buffer.slice(end + 1);
        let answer;
        try { answer = `ok ${JSON.stringify(run(line))}\n`; }
        catch (error) { answer = `error ${error.message}\n`; }
        socket.write(answer);
      }
      if (Buffer.byteLength(buffer) > MAX_LINE) socket.destroy();
    });
  });
  return { server, host, port };
}

module.exports = { createConsole };
