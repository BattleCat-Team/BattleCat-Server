// Loopback inventory console: one command per line; replies are `ok <json>` or `error <message>`.
import net from "node:net";
import { createInventory } from "./inventory.js";
import { createProgression } from "./progression.js";
import { socialSnapshot } from "./social.js";

const HELP = [
  "help | players",
  "debug-profile <name>: creates an open-mode debug profile and completes first boot",
  "session <sessionId> <profile> <appBuildId>: checks whether an admitted game session is still authorized",
  "social-state <profile> <appBuildId>: shows the party roster and social requests for a player",
  "summary <profile>: per store item category, the player's items, all items and whether everyone owns it",
  "grant <profile> <category> | revoke <profile> <category>: the category's items in the player's inventory",
  "reset <profile>: empties the player's inventory, equipped cosmetics, custom loadouts and progression",
  "delete <profile>: deletes the player with all their data; the name can sign in again as a new profile",
  "ban <profile> | unban <profile>: a banned player cannot sign in, and connected sessions end at their next check",
  "player <profile> <appBuildId>: owned store UIDs, equipped cosmetics and custom loadouts, as the game server sends them",
  "equip <profile> <appBuildId> <slot> <item UID>: equips an owned cosmetic (slots: pose, playerCard, emojiPack, outfit.<character GUID>)",
  "loadout <profile> <appBuildId> <index> <edit|primary|secondary> <JSON>: saves a loadout; primary/secondary restore that weapon's setup; returns the saved loadout",
  "select-loadout <profile> <appBuildId> <custom|preset> <index|UID>: remembers the last selected loadout",
  "progression <profile> <build>: player level/XP, weapon levels/XP, career stats, skill rating, badges and last match result",
  "match-complete <profile> <JSON>: records a completed match, updates XP/weapons/stats/badges/last-match and returns the delta",
  "grant-xp <profile> <amount>: grants BattleCatXP to a player",
  "legacy-opt-in <profile> <group UID|none>: makes an opt-in legacy challenge group the active one",
  "relock-challenges <profile>: revokes the legacy challenge rewards the player has not earned",
  "grant-weapon-xp <profile> <weapon UID> <amount>: grants WeaponXP and checks mastery skin unlocks",
  "grant-character-xp <profile> <character UID> <amount>: grants character XP and checks mastery rewards",
  "prestige-start <profile> <appBuildId>: starts the player's next Prestige track and locks non-starting gear",
  "prestige-unlock <profile> <item UID>: spends one Prestige Token to unlock a prestige-locked weapon or gadget",
  "grant-prestige-xp <profile> <amount>: grants PrestigeXP while on an active Prestige track",
  "reset-progression <profile> <all|player|prestige|weapons|weapons:<UID>|badges|challenges|stats|last_match>: resets progression individually or all at once; all, badges and challenges relock unearned challenge rewards",
  "The last argument takes the rest of the line.",
];
const MAX_LINE = 16384;
const MAX_MATCH_LINE = 131072;
const MATCH_COMMAND = /^\s*match-complete[ \t]/u;
const HTTP_REQUEST = /^[A-Z]+ \S+ HTTP\/\d/u;

function exceedsLineLimit(line) {
  return Buffer.byteLength(line) > (MATCH_COMMAND.test(line) ? MAX_MATCH_LINE : MAX_LINE);
}

/// A command's arguments; the last of `count` takes the rest of the line, so a loadout's JSON
/// may contain spaces.
function argumentsOf(line, count) {
  let rest = /^\S*\s*(.*)$/su.exec(line.trim())[1];
  const args = [];
  while (rest && args.length < count - 1) {
    const [, word, after] = /^(\S+)\s*(.*)$/su.exec(rest);
    args.push(word);
    rest = after;
  }
  if (rest) args.push(rest);
  return args;
}

export function createConsole({ address, auth, config, logger, partyService }) {
  const [host, port] = [address.slice(0, address.lastIndexOf(":")), Number(address.slice(address.lastIndexOf(":") + 1))];
  if (!["127.0.0.1", "::1"].includes(host) || !Number.isInteger(port) || port < 1 || port > 65535)
    throw new Error("XD_BACKEND_CONSOLE must be a loopback host:port");
  const inventory = createInventory(auth, config);
  const progression = createProgression(auth, inventory);
  const commands = {
    "debug-profile": (name) => {
      const user = auth.debugProfile(name);
      const spaceId = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
      const existing = auth.listEntities(user.id, spaceId).find(row => row.type === "GeneralProfileSave" && row.name === "GeneralProfileSave");
      auth.saveEntity({ profileId: user.id, spaceId, type: "GeneralProfileSave", name: "GeneralProfileSave",
        tags: existing?.tags ?? "[]", obj: JSON.stringify({ ...JSON.parse(existing?.obj ?? "{}"), has_completed_first_boot: true }) });
      return user;
    },
    help: () => HELP,
    players: () => inventory.players(),
    session: (sessionId, profile, build) => (auth.checkGameSession(sessionId, profile, build), {}),
    "social-state": (profile, build) => {
      if (!partyService || !auth.findAccount(profile) || !auth.activeBuilds().includes(build))
        throw new Error("Unknown profile or build");
      return socialSnapshot(auth, partyService, profile, build);
    },
    summary: (profile) => inventory.summary(profile),
    grant: (profile, category) => (inventory.grant(profile, category), {}),
    revoke: (profile, category) => (inventory.revoke(profile, category), {}),
    reset: (profile) => (inventory.reset(profile), {}),
    delete: (profile) => (inventory.remove(profile), {}),
    ban: (profile) => (inventory.ban(profile, true), {}),
    unban: (profile) => (inventory.ban(profile, false), {}),
    player: (profile, build) => inventory.player(profile, build),
    equip: (profile, build, slot, item) => (inventory.equip(profile, build, slot, item), {}),
    loadout: (profile, build, index, mode, json) => inventory.saveLoadout(profile, build, index, mode, json),
    "select-loadout": (profile, build, kind, value) => (inventory.selectLoadout(profile, build, kind, value), {}),
    progression: (profile, build) => progression.get(profile, build),
    "match-complete": (profile, json) => progression.recordMatch(profile, json),
    "grant-xp": (profile, amount) => progression.grantXp(profile, amount),
    "legacy-opt-in": (profile, group) => progression.legacyOptIn(profile, group),
    "relock-challenges": (profile) => progression.relockChallenges(profile),
    "grant-weapon-xp": (profile, weaponUid, amount) => progression.grantWeaponXp(profile, weaponUid, amount),
    "grant-character-xp": (profile, character, amount) => progression.grantCharacterXp(profile, character, amount),
    "prestige-start": (profile, build) => progression.startPrestige(profile, build),
    "prestige-unlock": (profile, itemUid) => progression.unlockPrestigeGear(profile, itemUid),
    "grant-prestige-xp": (profile, amount) => progression.grantPrestigeXp(profile, amount),
    "reset-progression": (profile, spec) => progression.reset(profile, spec),
  };

  function run(line) {
    const verb = /^\S*/u.exec(line.trim())[0];
    const command = Object.hasOwn(commands, verb) ? commands[verb] : null;
    if (!command) throw new Error(`unknown command ${JSON.stringify(verb)}; see help`);
    const args = argumentsOf(line, command.length);
    if (args.length !== command.length) throw new Error(`${verb} takes ${command.length} arguments; see help`);
    const result = command(...args);
    if (["grant", "revoke", "equip", "loadout", "reset", "delete", "ban", "unban"].includes(verb)) logger.info("console.changed", { command: verb, args });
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
        if (exceedsLineLimit(line)) { socket.destroy(); return; }
        // A web page can reach loopback ports; its HTTP request must not run the body's lines as commands.
        if (HTTP_REQUEST.test(line)) { socket.destroy(); return; }
        buffer = buffer.slice(end + 1);
        let answer;
        try { answer = `ok ${JSON.stringify(run(line))}\n`; }
        catch (error) { answer = `error ${error.message}\n`; }
        socket.write(answer);
      }
      if (exceedsLineLimit(buffer)) socket.destroy();
    });
  });
  return { server, host, port };
}
