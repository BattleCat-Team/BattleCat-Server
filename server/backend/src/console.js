// Loopback inventory console: one command per line; replies are `ok <json>` or `error <message>`.
import net from "node:net";
import { createInventory } from "./inventory.js";
import { createProgression } from "./progression.js";
import { createRewardsTrack } from "./rewards-track.js";
import { socialSnapshot } from "./social.js";

const HELP = [
  "help | players",
  "debug-profile <name>: creates an open-mode debug profile and completes first boot",
  "session <sessionId> <profile> <appBuildId>: checks whether an admitted game session is still authorized",
  "social-state <profile> <appBuildId>: shows the party roster and social requests for a player",
  "summary <profile>: per store item category, the player's items, all items and whether everyone owns it",
  "grant <profile> <category> | revoke <profile> <category>: the category's items in the player's inventory",
  "unlock-attachments <profile> | lock-attachments <profile>: unlocks or relocks all weapon attachments for the player",
  "reset <profile>: empties the player's inventory, equipped cosmetics, custom loadouts and progression",
  "delete <profile>: deletes the player with all their data; the name can sign in again as a new profile",
  "ban <profile> | unban <profile>: a banned player cannot sign in, and connected sessions end at their next check",
  "chat-ban <profile> <hours> | chat-unban <profile>: drops the player's chat messages for that long, 0 until lifted; takes effect at once",
  "player <profile> <appBuildId>: owned store UIDs, equipped cosmetics and custom loadouts, as the game server sends them",
  "equip <profile> <appBuildId> <slot> <item UID>: equips an owned cosmetic (slots: pose, playerCard, emojiPack, outfit.<character GUID>)",
  "loadout <profile> <appBuildId> <index> <edit|primary|secondary> <JSON>: saves a loadout; primary/secondary restore that weapon's setup; returns the saved loadout",
  "select-playlists <profile> <appBuildId> <UID,...|none>: remembers the custom playlist",
  "select-loadout <profile> <appBuildId> <custom|preset> <index|UID>: remembers the last selected loadout",
  "progression <profile> <build>: player level/XP, weapon levels/XP, career stats, skill rating, badges and last match result",
  "match-complete <profile> <JSON>: records a completed match, updates XP/weapons/stats/badges/last-match and returns the delta",
  "match-left <profile> <JSON>: adds the playtime and combat totals of a match the player left early to the career",
  "grant-xp <profile> <amount>: grants BattleCatXP to a player",
  "rewards-track: the rewards track's configuration, its file and what is wrong with it; rewards-items lists the items it may give",
  "rewards-track-save <JSON>: checks and saves the configuration in the server's data folder | rewards-track-default: goes back to the one shipped with the server",
  "rewards-status <profile>: a player's XP and tier in each track | grant-rewards-xp <profile> <amount>: adds XP to their current track",
  "legacy-opt-in <profile> <group UID|none>: makes an opt-in legacy challenge group the active one",
  "relock-challenges <profile>: revokes the legacy challenge rewards the player has not earned",
  "grant-weapon-xp <profile> <weapon UID> <amount>: grants WeaponXP and checks mastery skin unlocks",
  "grant-character-xp <profile> <character UID> <amount>: grants character XP and checks mastery rewards",
  "prestige-start <profile> <appBuildId>: starts the player's next Prestige track and locks non-starting gear",
  "prestige-unlock <profile> <item UID>: spends one Prestige Token to unlock a prestige-locked weapon or gadget",
  "grant-prestige-xp <profile> <amount>: grants PrestigeXP while on an active Prestige track",
  "xp-events [<weapon> <player> <character>]: gets or sets live 2x XP event toggles (true/false)",
  "reset-progression <profile> <all|player|prestige|weapons|weapons:<UID>|badges|challenges|stats|rewards|last_match>: resets progression individually or all at once; rewards also takes back what the track gave; all, badges and challenges relock unearned challenge rewards",
  "flags <profile>: the player's latest matches that the anti-cheat flagged, and why",
  "clear-flag <profile> <matchId>: dismisses one flagged match entry for the player",
  "clear-flags <profile>: dismisses all flagged match entries for the player",
  "clear-flying-flags: removes legacy ground-detection (flying) flags across all players",
  "anticheat-report <profile> <JSON>: records anti-cheat telemetry locally and forwards to Central when federated",
  "node-create <name> [optionsJson]: (central) creates an interconnected node and prints its one-time NodeKey",
  "node-update <nodeId> <optionsJson>: (central) updates a node's sync permissions (allowProgression, allowPlaylists, allowFriends, maxXpMultiplier)",
  "node-list: (central) lists registered interconnected nodes and their status",
  "node-revoke <nodeId> | node-restore <nodeId>: (central) immediately revokes or restores a node key",
  "node-audit <nodeId|all>: (central) shows recent anti-XP-exploit anomalies",
  "node-anticheat [nodeId|profileId|all]: (central) shows recent anti-cheat telemetry reports",
  "The last argument takes the rest of the line.",
];
const MAX_LINE = 16384;
const MAX_MATCH_LINE = 131072;
const MATCH_COMMAND = /^\s*match-complete[ \t]/u;
const MAX_TRACK_LINE = 1 << 20;
const TRACK_COMMAND = /^\s*rewards-track-save[ \t]/u;
const HTTP_REQUEST = /^[A-Z]+ \S+ HTTP\/\d/u;

function exceedsLineLimit(line) {
  return Buffer.byteLength(line) > (MATCH_COMMAND.test(line) ? MAX_MATCH_LINE : TRACK_COMMAND.test(line) ? MAX_TRACK_LINE : MAX_LINE);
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

export function createConsole({ address, auth, config, logger, partyService, queueService = null, hostingState = null, federationStore = null, federationClient = null, inventory: sharedInventory = null,
  rewards = createRewardsTrack({ auth, config, logger }) }) {
  const [host, port] = [address.slice(0, address.lastIndexOf(":")), Number(address.slice(address.lastIndexOf(":") + 1))];
  if (!["127.0.0.1", "::1"].includes(host) || !Number.isInteger(port) || port < 1 || port > 65535)
    throw new Error("XD_BACKEND_CONSOLE must be a loopback host:port");
  const envBool = (name) => ["1", "true", "yes", "on"].includes(String(process.env[name] ?? "").trim().toLowerCase());
  const inventory = sharedInventory ?? createInventory(auth, config);
  const progression = createProgression(auth, inventory, {
    weapon: envBool("XD_DOUBLE_WEAPON_XP"),
    player: envBool("XD_DOUBLE_PLAYER_XP"),
    character: envBool("XD_DOUBLE_CHARACTER_XP"),
  }, rewards);
  const syncMongo = (profile) => federationStore?.syncPlayerProgression(auth, profile);
  const syncProgression = () => Boolean(federationClient?.effectiveSync?.progression);
  const requireCentral = () => {
    if (!federationStore) throw new Error("node management commands require [Federation] Role=central");
    return federationStore;
  };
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
    flags: (profile) => auth.playerFlags(profile),
    "clear-flag": (profile, matchId) => ({ cleared: auth.clearPlayerFlags(profile, matchId) }),
    "clear-flags": (profile) => ({ cleared: auth.clearPlayerFlags(profile) }),
    "clear-flying-flags": () => auth.clearFlyingOnlyFlags(),
    "max-players": (next) => {
      if (!queueService) throw new Error("Queue service not available");
      return next === undefined ? queueService.stats() : queueService.setLimit(next);
    },
    "queue-bypass-roles": (raw) => {
      if (raw === undefined) return { roleIds: auth.queueBypassRoleIds?.() ?? [] };
      const roleIds = auth.setQueueBypassRoleIds?.(raw === "none" ? "" : raw) ?? [];
      return { roleIds };
    },
    "hosting-modes": (dedicatedArg, p2pArg) => {
      if (!hostingState) throw new Error("Hosting mode control not available");
      if (dedicatedArg === undefined && p2pArg === undefined) return { ...hostingState };
      const parseBool = (v, label) => {
        if (v === "true" || v === "1") return true;
        if (v === "false" || v === "0") return false;
        throw new Error(`${label} must be true or false`);
      };
      const dedicated = parseBool(dedicatedArg, "dedicated");
      const p2p = parseBool(p2pArg, "p2p");
      if (!dedicated && !p2p) throw new Error("At least one hosting mode (dedicated or p2p) must stay enabled");
      if (dedicated && !hostingState.dedicatedAvailable) throw new Error("Restart required to start dedicated game server");
      if (p2p && !hostingState.p2pAvailable) throw new Error("Restart required to start P2P hub");
      hostingState.dedicated = dedicated;
      hostingState.p2p = p2p;
      return { ...hostingState };
    },
    "xp-events": (weaponArg, playerArg, characterArg) => {
      if (weaponArg === undefined && playerArg === undefined && characterArg === undefined) {
        return progression.getXpEvents();
      }
      const parseBool = (v, label) => {
        if (v === "true" || v === "1") return true;
        if (v === "false" || v === "0") return false;
        throw new Error(`${label} must be true or false`);
      };
      return progression.setXpEvents({
        weapon: parseBool(weaponArg, "weapon"),
        player: parseBool(playerArg, "player"),
        character: parseBool(characterArg, "character"),
      });
    },
    session: async (sessionId, profile, build) => {
      // Community nodes validate their own locally issued sessions (which enforce both local and central bans).
      auth.checkGameSession(sessionId, profile, build);
      return {};
    },
    "social-state": async (profile, build) => {
      if (!partyService || !auth.findAccount(profile) || !auth.activeBuilds().includes(build))
        throw new Error("Unknown profile or build");
      return socialSnapshot(auth, partyService, profile, build, federationClient);
    },
    summary: (profile) => inventory.summary(profile),
    unlocks: (raw) => raw === undefined ? inventory.getUnlocks() : inventory.setUnlocks(raw),
    grant: (profile, category) => (inventory.grant(profile, category), {}),
    revoke: (profile, category) => (inventory.revoke(profile, category), {}),
    "unlock-attachments": (profile) => (inventory.setAttachmentsUnlocked(profile, true), {}),
    "lock-attachments": (profile) => (inventory.setAttachmentsUnlocked(profile, false), {}),
    reset: (profile) => (inventory.reset(profile), {}),
    delete: (profile) => (inventory.remove(profile), {}),
    ban: (profile) => (inventory.ban(profile, true), {}),
    unban: (profile) => (inventory.ban(profile, false), {}),
    "chat-ban": (profile, hours) => inventory.chatBan(profile, hours),
    "chat-unban": (profile) => (inventory.chatUnban(profile), {}),
    player: async (profile, build) => {
      if (syncProgression()) {
        const snap = await federationClient.fetchPlayerSnapshot(profile, build);
        return snap.player;
      }
      const rewardsTrack = rewards.player(profile, build); // First: it gives rewards that are due.
      return { ...inventory.player(profile, build), rewardsTrack };
    },
    "activate-booster": async (profile, build, store) => {
      if (syncProgression()) return federationClient.activateBooster(profile, build, store);
      return inventory.activateBooster(profile, build, store);
    },
    "use-boosters": async (profile, participation, weaponMs, factionMs) => {
      if (syncProgression()) return federationClient.useBoosters(profile, participation, Number(weaponMs), Number(factionMs));
      return inventory.useBoosters(profile, participation, weaponMs, factionMs);
    },
    equip: async (profile, build, slot, item) => {
      if (syncProgression()) { await federationClient.equip(profile, build, slot, item); return {}; }
      inventory.equip(profile, build, slot, item);
      return {};
    },
    loadout: async (profile, build, index, mode, json) => {
      if (syncProgression()) return federationClient.saveLoadout(profile, build, index, mode, JSON.parse(json));
      return inventory.saveLoadout(profile, build, index, mode, json);
    },
    "select-playlists": async (profile, build, list) => {
      if (syncProgression()) { await federationClient.selectPlaylists(profile, build, list); return {}; }
      inventory.selectPlaylists(profile, build, list);
      return {};
    },
    "select-loadout": async (profile, build, kind, value) => {
      if (syncProgression()) { await federationClient.selectLoadout(profile, build, kind, value); return {}; }
      inventory.selectLoadout(profile, build, kind, value);
      return {};
    },
    progression: async (profile, build) => {
      if (syncProgression()) {
        const snap = await federationClient.fetchPlayerSnapshot(profile, build);
        return snap.progression;
      }
      return progression.get(profile, build);
    },
    "match-complete": async (profile, json) => {
      if (syncProgression()) {
        const parsed = JSON.parse(json);
        const res = await federationClient.reportMatch({
          profileId: profile,
          matchId: parsed?.lastMatchResult?.matchId ?? "",
          match: parsed,
          requireNonce: false,
        });
        return res.delta;
      }
      const delta = progression.recordMatch(profile, json);
      syncMongo(profile);
      return delta;
    },
    "match-left": async (profile, json) => {
      if (syncProgression()) {
        await federationClient.reportMatchLeft(profile, JSON.parse(json));
        return {};
      }
      progression.recordLeave(profile, json);
      syncMongo(profile);
      return {};
    },
    "rewards-track": () => rewards.describe(),
    "rewards-items": () => rewards.items(),
    "rewards-track-save": (json) => rewards.save(json),
    "rewards-track-default": () => rewards.useDefault(),
    "rewards-status": (profile) => rewards.status(profile),
    "grant-rewards-xp": (profile, amount) => { const r = rewards.grantXp(profile, amount); syncMongo(profile); return r; },
    "grant-xp": (profile, amount) => { const r = progression.grantXp(profile, amount); syncMongo(profile); return r; },
    "legacy-opt-in": async (profile, group) => {
      if (syncProgression()) return federationClient.legacyOptIn(profile, group);
      const r = progression.legacyOptIn(profile, group);
      syncMongo(profile);
      return r;
    },
    "relock-challenges": (profile) => { const r = progression.relockChallenges(profile); syncMongo(profile); return r; },
    "grant-weapon-xp": (profile, weaponUid, amount) => { const r = progression.grantWeaponXp(profile, weaponUid, amount); syncMongo(profile); return r; },
    "grant-character-xp": (profile, character, amount) => { const r = progression.grantCharacterXp(profile, character, amount); syncMongo(profile); return r; },
    "prestige-start": async (profile, build) => {
      if (syncProgression()) return federationClient.prestigeStart(profile, build);
      const r = progression.startPrestige(profile, build);
      syncMongo(profile);
      return r;
    },
    "prestige-unlock": async (profile, itemUid) => {
      if (syncProgression()) return federationClient.prestigeUnlock(profile, itemUid);
      const r = progression.unlockPrestigeGear(profile, itemUid);
      syncMongo(profile);
      return r;
    },
    "grant-prestige-xp": (profile, amount) => { const r = progression.grantPrestigeXp(profile, amount); syncMongo(profile); return r; },
    "reset-progression": (profile, spec) => { const r = progression.reset(profile, spec); syncMongo(profile); return r; },
    "anticheat-report": async (profile, json) => {
      const parsed = JSON.parse(json);
      const account = auth.findAccount(profile);
      const report = { ...parsed, profileId: profile, username: parsed.username || account?.username || "" };
      logger?.warn?.("anticheat.report", report);
      if (account && report.flags?.length) auth.addPlayerFlags(profile, report.matchId, {
        kills: report.kills,
        deaths: report.deaths,
        recordingSeconds: Number.isFinite(report.recordingSeconds) ? Math.max(0, Math.trunc(report.recordingSeconds)) : null,
        flags: report.flags,
      });
      if (federationStore) {
        return federationStore.recordAntiCheatReport("central", config.serverName ?? "BattleCat", report);
      }
      if (federationClient) {
        try {
          return await federationClient.reportAntiCheat(report);
        } catch (error) {
          logger?.warn?.("federation.anticheat_forward_failed", { profileId: profile, message: error.message });
          return { ok: false, forwarded: false };
        }
      }
      return { ok: true };
    },
    "node-create": (raw) => {
      const split = /^(\S+)(?:\s+([\s\S]+))?$/u.exec(String(raw ?? "").trim());
      if (!split) throw new Error("node-create requires <name> [optionsJson]");
      const options = split[2] ? JSON.parse(split[2]) : {};
      return requireCentral().createNode(split[1], options);
    },
    "node-update": (nodeId, optionsJson) => requireCentral().updateNodePermissions(nodeId, JSON.parse(optionsJson)),
    "node-list": () => requireCentral().listNodes(),
    "node-active": () => requireCentral().activeNodes(),
    "node-revoke": (nodeId) => requireCentral().revokeNode(nodeId),
    "node-restore": (nodeId) => requireCentral().restoreNode(nodeId),
    "node-audit": (nodeId) => requireCentral().auditAnomalies(nodeId === "all" ? null : nodeId),
    "node-anticheat": (filter) => requireCentral().listAntiCheatReports(filter),
  };

  const optionalQuery = new Set(["max-players", "queue-bypass-roles", "hosting-modes", "xp-events", "unlocks", "node-anticheat"]);

  function run(line) {
    const verb = /^\S*/u.exec(line.trim())[0];
    const command = Object.hasOwn(commands, verb) ? commands[verb] : null;
    if (!command) throw new Error(`unknown command ${JSON.stringify(verb)}; see help`);
    const args = argumentsOf(line, command.length);
    if (args.length !== command.length && !(optionalQuery.has(verb) && args.length === 0))
      throw new Error(`${verb} takes ${command.length} arguments; see help`);
    const result = command(...args);
    if (["grant", "revoke", "equip", "loadout", "reset", "delete", "ban", "unban", "chat-ban", "chat-unban", "clear-flag", "clear-flags", "clear-flying-flags", "rewards-track-default"].includes(verb)) logger.info("console.changed", { command: verb, args });
    return result;
  }

  const server = net.createServer((socket) => {
    let buffer = "";
    let chain = Promise.resolve();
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
        chain = chain.then(async () => {
          if (socket.destroyed) return;
          let answer;
          try { answer = `ok ${JSON.stringify(await run(line))}\n`; }
          catch (error) { answer = `error ${error.message}\n`; }
          if (!socket.destroyed) socket.write(answer);
        });
      }
      if (exceedsLineLimit(buffer)) socket.destroy();
    });
  });
  return { server, host, port };
}
