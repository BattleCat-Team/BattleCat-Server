// Loopback console for the game server and the panel: one command per line, answered with
// `ok <json>` or `error <message>`, like the game server's admin console. It reads and changes
// the players' store inventories and equipped cosmetics (src/inventory.js).
import net from "node:net";
import { createInventory } from "./inventory.js";

const HELP = [
  "help | players",
  "summary <profile>: per store item category, the player's items, all items and whether everyone owns it",
  "grant <profile> <category> | revoke <profile> <category>: the category's items in the player's inventory",
  "reset <profile>: empties the player's inventory and equipped cosmetics",
  "delete <profile>: deletes the player with all their data; the name can sign in again as a new profile",
  "player <profile> <appBuildId>: owned store UIDs and equipped cosmetics, as the game server sends them",
  "equip <profile> <appBuildId> <slot> <item UID>: equips an owned cosmetic (slots: pose, playerCard, emojiPack, outfit.<character GUID>)",
];
const MAX_LINE = 4096;

/// `address`: host:port on the loopback interface.
export function createConsole({ address, auth, config, logger }) {
  const [host, port] = [address.slice(0, address.lastIndexOf(":")), Number(address.slice(address.lastIndexOf(":") + 1))];
  if (!["127.0.0.1", "::1"].includes(host) || !Number.isInteger(port) || port < 1 || port > 65535)
    throw new Error("XD_BACKEND_CONSOLE must be a loopback host:port");
  const inventory = createInventory(auth, config);
  const commands = {
    help: () => HELP,
    players: () => inventory.players(),
    summary: (profile) => inventory.summary(profile),
    grant: (profile, category) => (inventory.grant(profile, category), {}),
    revoke: (profile, category) => (inventory.revoke(profile, category), {}),
    reset: (profile) => (inventory.reset(profile), {}),
    delete: (profile) => (inventory.remove(profile), {}),
    player: (profile, build) => inventory.player(profile, build),
    equip: (profile, build, slot, item) => (inventory.equip(profile, build, slot, item), {}),
  };

  function run(line) {
    const [verb, ...args] = line.trim().split(/\s+/u);
    const command = Object.hasOwn(commands, verb) ? commands[verb] : null;
    if (!command) throw new Error(`unknown command ${JSON.stringify(verb)}; see help`);
    if (args.length !== command.length) throw new Error(`${verb} takes ${command.length} arguments; see help`);
    const result = command(...args);
    if (["grant", "revoke", "equip", "reset", "delete"].includes(verb)) logger.info("console.changed", { command: verb, args });
    return result;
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
      if (buffer.length > MAX_LINE) socket.destroy();
    });
  });
  return { server, host, port };
}
