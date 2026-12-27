// The free rewards track: tracks of tiers that give store items for XP, shown by the client's
// battle pass screen. See docs/rewards-track.md.
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import buildPolicy from "./build-policy.cjs";
import storeItems from "./store-items.cjs";

const DEFAULT_FILE = fileURLToPath(new URL("../config/rewards-track.json", import.meta.url));
const HOST_FILE = "rewards-track.json";
const MAX_FILE_BYTES = 1 << 20;
const MAX_XP = 1_000_000_000;
/// Categories whose items stack: each grant adds one. Every other item is owned once.
const STACKABLE = new Set(["Boosters"]);
/// Store entries that are no items a player can hold.
const NO_REWARD = new Set(["Rewards"]);
const XP_DEFAULTS = Object.freeze({ playerXp: 1, dailyChallenges: 1, perMatch: 0, perWin: 0 });
/// The client divides a track's XP by one cost for all tiers. With unequal costs it gets percents.
const PERCENT = 100;

const isObject = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const upper32 = (text) => createHash("md5").update(text).digest("hex").toUpperCase();

/// The builds whose client shows the track, with their items and item art.
const BUILDS = new Map(buildPolicy.BUILDS.filter((build) => build.rewardsTrack).map((build) => {
  const file = path.join(buildPolicy.DATA_DIRECTORY, "builds", build.name, "item-art.json");
  const art = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, "utf8")).items : {};
  return [build.appBuildId, { items: storeItems.STORE_ITEMS[build.appBuildId], art }];
}));

/// The game's own file name of an item, e.g. player_card_0001; several badges or boosters share one.
const stem = (item) => item.path.slice(item.path.lastIndexOf("/") + 1).split(".")[0].toLowerCase();

const TYPE_NAMES = Object.freeze({ WeaponSkins: "Weapon skin", Outfits: "Outfit", PlayerCards: "Player card", Poses: "Pose",
  EmojiPacks: "Emoji pack", Emojis: "Emoji", Reticles: "Reticle", Badges: "Badge", Weapons: "Weapon", Characters: "Character",
  Factions: "Faction", Boosters: "XP booster" });

function displayName(item) {
  if (item.category === "Badges" && /^\d+$/u.test(item.name ?? "")) return `Badge ${item.name}`;
  return item.name ?? TYPE_NAMES[item.category] ?? item.category;
}

/// Finds items by store UID, item UID or unique file name.
function itemIndex(items) {
  const index = new Map(), names = new Map();
  for (const item of items) names.set(stem(item), names.has(stem(item)) ? null : item);
  for (const [name, item] of names) if (item) index.set(name, item);
  for (const item of items) index.set(item.item.toLowerCase(), item).set(item.store.toLowerCase(), item);
  return index;
}

/// Checks a configuration and resolves its items. Throws one error naming every problem.
export function parseTracks(data, { items, unreleased = false }) {
  const problems = [];
  const fail = (at, message) => { problems.push(`${at}: ${message}`); };
  const known = (value, keys, at) => {
    for (const key of Object.keys(value)) if (!keys.includes(key)) fail(at, `unknown setting "${key}"`);
  };
  const number = (value, at, { min, max, whole = true, fallback }) => {
    if (value === undefined && fallback !== undefined) return fallback;
    if (typeof value !== "number" || !Number.isFinite(value) || value < min || value > max || (whole && !Number.isInteger(value))) {
      fail(at, `must be a ${whole ? "whole number" : "number"} from ${min} to ${max}`);
      return fallback ?? min;
    }
    return value;
  };
  const flag = (value, at) => {
    if (value !== undefined && typeof value !== "boolean") fail(at, "must be true or false");
    return value !== false;
  };
  const text = (value, at, max, required) => {
    if (value === undefined && !required) return "";
    if (typeof value !== "string" || value.length > max || (required && !value.trim())) fail(at, `must be text of up to ${max} characters`);
    return String(value ?? "");
  };
  const date = (value, at) => {
    if (value === undefined || value === null) return null;
    const time = typeof value === "string" ? Date.parse(value) : NaN;
    if (!Number.isFinite(time)) fail(at, "must be a date such as 2027-01-31T09:00:00Z");
    return time;
  };
  if (!isObject(data) || !Array.isArray(data.tracks)) throw new Error("the rewards track needs a tracks list");
  known(data, ["enabled", "xp", "tracks"], "file");
  if (data.tracks.length > 100) throw new Error("the rewards track holds at most 100 tracks");
  const rates = data.xp ?? {};
  if (!isObject(rates)) throw new Error("xp must hold the XP settings");
  known(rates, Object.keys(XP_DEFAULTS), "xp");
  const xp = Object.fromEntries(Object.entries(XP_DEFAULTS).map(([key, fallback]) =>
    [key, number(rates[key], `xp.${key}`, key.startsWith("per") ? { min: 0, max: 1_000_000, fallback } : { min: 0, max: 100, whole: false, fallback })]));
  const index = itemIndex(items);
  const ids = new Set();
  const tracks = data.tracks.map((track, position) => {
    const at = `tracks[${position}]`;
    if (!isObject(track) || !Array.isArray(track.tiers)) { fail(at, "needs a tiers list"); return null; }
    known(track, ["id", "enabled", "name", "description", "startsAt", "endsAt", "xpPerTier", "tiers"], at);
    if (typeof track.id !== "string" || !/^[a-z0-9][a-z0-9_-]{0,63}$/u.test(track.id)) fail(`${at}.id`, "must be lower-case letters, digits, - or _");
    else if (ids.has(track.id)) fail(`${at}.id`, `"${track.id}" is used twice`);
    ids.add(track.id);
    const startsAt = date(track.startsAt, `${at}.startsAt`), endsAt = date(track.endsAt, `${at}.endsAt`);
    if (startsAt !== null && endsAt !== null && endsAt <= startsAt) fail(`${at}.endsAt`, "must be after startsAt");
    if (track.tiers.length < 1 || track.tiers.length > 200) fail(`${at}.tiers`, "must hold 1 to 200 tiers");
    const xpPerTier = number(track.xpPerTier, `${at}.xpPerTier`, { min: 1, max: 1_000_000 });
    const seen = new Map();
    const tiers = track.tiers.map((tier, tierIndex) => {
      const tierAt = `${at} tier ${tierIndex + 1}`;
      if (!isObject(tier) || !Array.isArray(tier.rewards)) { fail(tierAt, "needs a rewards list"); return null; }
      known(tier, ["xp", "rewards"], tierAt);
      if (tier.rewards.length > 4) fail(tierAt, "holds at most 4 rewards");
      return {
        xp: number(tier.xp, `${tierAt} xp`, { min: 1, max: 1_000_000, fallback: xpPerTier }),
        rewards: tier.rewards.map((reward) => {
          if (!isObject(reward) || typeof reward.item !== "string") { fail(tierAt, "each reward needs an item"); return null; }
          known(reward, ["item", "quantity", "name", "note"], tierAt);
          const item = index.get(reward.item.trim().toLowerCase());
          if (!item) { fail(tierAt, `unknown item "${reward.item}"`); return null; }
          if (NO_REWARD.has(item.category)) fail(tierAt, `${reward.item} is no item players can own`);
          if (item.unreleased && !unreleased) fail(tierAt, `${reward.item} was never released; set UnreleasedStoreItems=true to use it`);
          if (item.default) fail(tierAt, `every player already has ${reward.item}`);
          const quantity = number(reward.quantity, `${tierAt} quantity`, { min: 1, max: STACKABLE.has(item.category) ? 100 : 1, fallback: 1 });
          if (!STACKABLE.has(item.category)) {
            if (seen.has(item.store)) fail(tierAt, `${reward.item} is already in tier ${seen.get(item.store)}`);
            seen.set(item.store, tierIndex + 1);
          }
          return { item, quantity, name: text(reward.name, `${tierAt} name`, 80, false) || displayName(item) };
        }),
      };
    });
    return { id: track.id, enabled: flag(track.enabled, `${at}.enabled`), name: text(track.name, `${at}.name`, 80, true),
      description: text(track.description, `${at}.description`, 300, false), startsAt, endsAt, xpPerTier, tiers };
  });
  const enabled = flag(data.enabled, "enabled");
  if (problems.length) throw new Error(problems.slice(0, 12).join("; ") + (problems.length > 12 ? `; and ${problems.length - 12} more` : ""));
  for (const track of tracks) {
    track.total = track.tiers.reduce((sum, tier) => sum + tier.xp, 0);
    /// The tier cost the client is told, and the store UID its XP is counted in.
    track.interval = new Set(track.tiers.map((tier) => tier.xp)).size === 1 ? track.tiers[0].xp : PERCENT;
    track.progressItem = `B47C0000${upper32(`rewards-track/${track.id}`).slice(8)}`;
    if (track.total > MAX_XP) throw new Error(`track ${track.id} needs more than ${MAX_XP} XP`);
  }
  return Object.freeze({ enabled, xp: Object.freeze(xp), tracks });
}

/// How many tiers `xp` reaches, and the XP into the next one.
export function tierAt(track, xp) {
  let rest = xp, reached = 0;
  while (reached < track.tiers.length && rest >= track.tiers[reached].xp) rest -= track.tiers[reached++].xp;
  return { reached, rest: reached === track.tiers.length ? 0 : rest };
}

/// The track's XP as the client counts it: every tier costs `interval`.
export function shownXp(track, xp) {
  const { reached, rest } = tierAt(track, xp);
  return reached * track.interval + (rest ? Math.floor(rest * track.interval / track.tiers[reached].xp) : 0);
}

export function createRewardsTrack({ auth, config = {}, logger = null, now = Date.now }) {
  const hostFile = config.rewardsTrackFile ?? (config.authDataDirectory ? path.join(config.authDataDirectory, HOST_FILE) : null);
  const newest = BUILDS.values().next().value;
  let loaded = { enabled: false, xp: XP_DEFAULTS, tracks: [] }, source = null, raw = { enabled: false, tracks: [] }, stamp = null, problem = null;

  const parse = (text) => parseTracks(JSON.parse(text), { items: newest?.items ?? [], unreleased: Boolean(config.unreleasedStoreItems) });

  /// The configuration in force: the host's file, else the one shipped with the server. An invalid
  /// file is reported and leaves the last valid one in force.
  function tracks() {
    if (!newest) return loaded;
    const file = hostFile && fs.existsSync(hostFile) ? hostFile : DEFAULT_FILE;
    try {
      const stat = fs.statSync(file);
      const next = `${file}|${stat.mtimeMs}|${stat.size}`;
      if (next === stamp) return loaded;
      stamp = next;
      if (stat.size > MAX_FILE_BYTES) throw new Error("the file is larger than 1 MiB");
      const text = fs.readFileSync(file, "utf8");
      loaded = parse(text);
      raw = JSON.parse(text);
      source = file;
      problem = null;
    } catch (error) {
      if (problem !== error.message) logger?.warn("rewards_track.invalid_config", { file, message: error.message });
      problem = error.message;
    }
    return loaded;
  }

  function account(profileId) {
    const found = auth.findAccount(profileId);
    if (!found) throw new Error(`no player ${profileId}`);
    return found.id;
  }

  /// The tracks open now, in the order a player goes through them: timed ones before the others.
  function open(time) {
    const running = tracks().tracks.filter((track) => track.enabled
      && (track.startsAt === null || track.startsAt <= time) && (track.endsAt === null || track.endsAt > time));
    const timed = (track) => track.startsAt !== null || track.endsAt !== null;
    return [...running.filter(timed), ...running.filter((track) => !timed(track))];
  }

  const earned = (id) => new Map(auth.rewardsProgress(id).map(({ track_id, xp }) => [track_id, xp]));
  const xpIn = (progress, track) => Math.min(progress.get(track.id) ?? 0, track.total);

  /// The track the player works on: the first open one not complete, or the last one completed.
  function currentTrack(progress, time) {
    const candidates = open(time);
    return candidates.find((track) => xpIn(progress, track) < track.total) ?? candidates.at(-1) ?? null;
  }

  /// Gives the rewards of every reached tier the player did not get yet; also the ones a host added
  /// to tiers that were reached before. Items a host took away again stay away.
  function settle(id, progress = earned(id)) {
    const due = new Map();
    for (const track of tracks().tracks) {
      for (const tier of track.tiers.slice(0, tierAt(track, xpIn(progress, track)).reached)) {
        for (const { item, quantity } of tier.rewards) {
          const stack = STACKABLE.has(item.category);
          due.set(item.store, { stack, quantity: stack ? (due.get(item.store)?.quantity ?? 0) + quantity : 1 });
        }
      }
    }
    if (!due.size) return [];
    const given = new Map(auth.rewardsGranted(id).map(({ store_uid, quantity }) => [store_uid, quantity]));
    const grants = [...due].map(([store, { stack, quantity }]) => ({ store, stack, quantity: quantity - (given.get(store) ?? 0) }))
      .filter(({ quantity }) => quantity > 0);
    if (grants.length) auth.grantRewards(id, grants);
    return grants.map(({ store }) => store);
  }

  /// Adds XP to the player's track; what a finished track does not need goes to the next one.
  function add(id, amount) {
    const time = now();
    const progress = earned(id);
    const changed = new Map(), tiers = [];
    let left = Math.min(Math.trunc(amount), MAX_XP);
    while (left > 0 && tracks().enabled) {
      const track = open(time).find((candidate) => xpIn(progress, candidate) < candidate.total);
      if (!track) break;
      const before = xpIn(progress, track), after = Math.min(track.total, before + left);
      left -= after - before;
      progress.set(track.id, after);
      changed.set(track.id, after);
      const [from, to] = [tierAt(track, before).reached, tierAt(track, after).reached];
      if (to > from) tiers.push({ track: track.id, from, to });
    }
    if (changed.size) auth.saveRewardsProgress(id, [...changed]);
    return { xpGained: Math.max(0, Math.trunc(amount) - left), tiers, unlocked: settle(id, progress) };
  }

  const active = (appBuildId) => BUILDS.has(appBuildId) && tracks().enabled && open(now()).length > 0;

  return Object.freeze({
    active,
    /// The XP of a match, daily challenges or an admin's grant, by the configured rates.
    earn(profileId, { playerXp = 0, dailyXp = 0, matches = 0, wins = 0 }) {
      const { xp } = tracks();
      return add(account(profileId), Math.round(playerXp * xp.playerXp + dailyXp * xp.dailyChallenges + matches * xp.perMatch + wins * xp.perWin));
    },
    grantXp(profileId, amountText) {
      const amount = Number(amountText);
      if (!Number.isSafeInteger(amount) || amount < 1 || amount > MAX_XP) throw new Error(`expected integer in [1, ${MAX_XP}]`);
      const id = account(profileId);
      return { ...add(id, amount), status: this.status(id) };
    },
    /// What the game server sends at join: the XP of each track the player has some in, or null when no track is shown.
    player(profileId, appBuildId) {
      if (!active(appBuildId)) return null;
      const id = account(profileId);
      const progress = earned(id);
      settle(id, progress);
      return { progress: Object.fromEntries(open(now()).map((track) => [track.progressItem, shownXp(track, xpIn(progress, track))]).filter(([, xp]) => xp > 0)) };
    },
    /// The current track and the player's place in it.
    current(profileId, appBuildId) {
      if (!active(appBuildId)) return null;
      const progress = earned(account(profileId));
      const track = currentTrack(progress, now());
      const xp = xpIn(progress, track);
      return { track, xp, ...tierAt(track, xp), art: BUILDS.get(appBuildId).art };
    },
    status(profileId) {
      const progress = earned(account(profileId));
      const time = now();
      const current = tracks().enabled ? currentTrack(progress, time) : null;
      return { enabled: tracks().enabled, current: current?.id ?? null, tracks: tracks().tracks.map((track) => {
        const xp = xpIn(progress, track);
        return { id: track.id, name: track.name, open: open(time).includes(track), xp, total: track.total, tier: tierAt(track, xp).reached, tiers: track.tiers.length };
      }) };
    },
    /// Store UIDs the track gave the player, which other resets must not take away.
    granted: (profileId) => new Set(auth.rewardsGranted(profileId).map(({ store_uid }) => store_uid)),
    reset(profileId) {
      const id = account(profileId);
      auth.revokeItems(id, [...this.granted(id)]);
      auth.deleteRewards(id);
    },
    /// The configuration as the panel edits it, and what is wrong with the file.
    describe() {
      tracks();
      return { file: source, custom: source !== null && source === hostFile, error: problem, config: raw };
    },
    /// The items a track may give.
    items() {
      return (newest?.items ?? []).filter((item) => !NO_REWARD.has(item.category) && !item.default && (config.unreleasedStoreItems || !item.unreleased))
        .map((item) => {
          const { rarity = null, image } = newest.art[item.store] ?? {};
          return { item: item.store, name: displayName(item), file: stem(item), category: item.category, rarity,
            label: item.category === "Badges" && image ? path.parse(image).name : stem(item) };
        });
    },
    save(json) {
      if (!hostFile) throw new Error("this server has no data folder for the rewards track");
      if (Buffer.byteLength(json) > MAX_FILE_BYTES) throw new Error("the rewards track is larger than 1 MiB");
      parse(json);
      const temporary = `${hostFile}.tmp`;
      fs.writeFileSync(temporary, `${JSON.stringify(JSON.parse(json), null, 1)}\n`);
      fs.renameSync(temporary, hostFile);
      stamp = null;
      return this.describe();
    },
    /// Goes back to the track shipped with the server.
    useDefault() {
      if (hostFile) fs.rmSync(hostFile, { force: true });
      stamp = null;
      return this.describe();
    },
  });
}
