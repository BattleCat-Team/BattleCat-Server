// Per-player store ownership, cosmetics and custom loadouts. See docs/store.md.
import fs from "node:fs";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";
import storeItems from "./store-items.cjs";
import buildPolicy from "./build-policy.cjs";

const attachments = JSON.parse(fs.readFileSync(path.join(buildPolicy.DATA_DIRECTORY, "content/weapons/attachments.json"), "utf8"));
/// Store UIDs a legacy unlock challenge rewards: until earned they are locked, not missing.
const CHALLENGE_REWARDS = new Set(JSON.parse(fs.readFileSync(path.join(buildPolicy.DATA_DIRECTORY, "content/progression.json"), "utf8"))
  .legacyChallenges.flatMap(({ rewardStoreUids }) => rewardStoreUids));

/// Cosmetic slots the client equips through the game server, and the store category an item
/// of the slot belongs to.
export const SLOTS = Object.freeze({
  pose: "Poses", playerCard: "PlayerCards", emojiPack: "EmojiPacks",
  "badge.0": "Badges", "badge.1": "Badges", "badge.2": "Badges",
});
/// A character's preferred outfit is kept under this prefix and the character's GUID.
const OUTFIT = "outfit.";
const BOOSTERS = new Map([
  ["41923D23FF2FF84EF001EC208D607E8D", [2, 20]],
  ["4B1F57D2AD42278977582CFAEB1B2291", [2, 40]],
  ["4969AFDFB7A756344038099C7D0325B8", [2, 60]],
  ["4D5D0ACB26EA4FDD8A8EA34D7FEBF5A1", [3, 20]],
  ["48E5A4CE4B5B47DF833BB51118C62DB9", [3, 40]],
  ["42B230D87C879974FDC8CA8A56FF6994", [3, 60]],
]);

function slotCategory(slot) {
  if (Object.hasOwn(SLOTS, slot)) return SLOTS[slot];
  if (slot.startsWith(OUTFIT) && /^[0-9A-F]{32}$/u.test(slot.slice(OUTFIT.length))) return "Outfits";
  throw new Error(`unknown cosmetic slot ${slot}`);
}

function weaponItems(weapon) {
  return [weapon.item, ...weapon.attachments, ...weapon.mods.flatMap(([key, mods]) => [key, ...mods])];
}

function loadoutItems(entry) {
  const l = entry.loadout;
  return [l.primary, l.secondary].flatMap(weaponItems).concat(l.skill, l.gadget);
}

// ProfileOperation op 1 appends. Keep the last choice per native socket, including skins.
function normalizeWeapon(weapon, byItem) {
  const sockets = attachments.weapons[weapon.item]?.sockets;
  const occupied = new Set(), removed = new Set(), kept = [];
  for (const id of weapon.attachments.toReversed()) {
    let socket;
    if (byItem.get(id)?.category === "WeaponSkins") {
      socket = "skin";
    } else if (sockets && attachments.mods[id]) {
      const tags = attachments.mods[id].tags;
      const fitting = sockets.flatMap((accepted, index) => accepted.some(tag => tags.includes(tag)) ? [index] : []);
      // Unmeasured or ambiguous fittings remain for the game server to reject at grant.
      if (fitting.length === 1) socket = fitting[0];
    }
    if (socket !== undefined) {
      if (occupied.has(socket)) { removed.add(id); continue; }
      occupied.add(socket);
    }
    kept.push(id);
  }
  weapon.attachments = kept.reverse();
  weapon.mods = weapon.mods.filter(([key]) => !removed.has(key) || kept.includes(key));
  return weapon;
}

function normalizeLoadout(entry, byItem) {
  for (const weapon of [entry.loadout.primary, entry.loadout.secondary]) normalizeWeapon(weapon, byItem);
  return entry;
}

/// Console input must have the same bounded shape the game server can deserialize.
function validateLoadout(entry) {
  const object = (value, fields) => {
    if (!value || typeof value !== "object" || Array.isArray(value) ||
        Object.keys(value).length !== fields.length || fields.some((key) => !Object.hasOwn(value, key)))
      throw new Error(`a loadout object requires ${fields.join(", ")}`);
  };
  const text = (value, max) => {
    if (typeof value !== "string" || Buffer.byteLength(value) > max || value.includes("\0"))
      throw new Error(`loadout text must be at most ${max} bytes without NUL`);
  };
  const integer = (value, min, max) => {
    if (!Number.isInteger(value) || value < min || value > max) throw new Error("invalid loadout integer");
  };
  const uid = (value) => {
    if (typeof value !== "string" || !/^[0-9A-F]{32}$/u.test(value)) throw new Error("a loadout item UID is 32 uppercase hex digits");
  };
  const list = (value) => {
    if (!Array.isArray(value) || value.length > 8) throw new Error("a loadout list holds at most 8 items");
  };
  const localized = (value) => {
    object(value, ["id", "text", "number"]);
    uid(value.id); text(value.text, 128); integer(value.number, 0, 0xffffffff);
  };
  object(entry, ["name", "unknown", "loadout"]);
  text(entry.name, 64);
  if (!Array.isArray(entry.unknown) || entry.unknown.length !== 2) throw new Error("a loadout requires two metadata integers");
  entry.unknown.forEach((value) => integer(value, -0x80000000, 0x7fffffff));
  const l = entry.loadout;
  object(l, ["title", "description", "primary", "secondary", "skill", "gadget"]);
  localized(l.title); localized(l.description); uid(l.skill); uid(l.gadget);
  for (const weapon of [l.primary, l.secondary]) {
    object(weapon, ["item", "attachments", "mods", "texture"]);
    uid(weapon.item); text(weapon.texture, 128);
    list(weapon.attachments); weapon.attachments.forEach(uid);
    list(weapon.mods);
    for (const pair of weapon.mods) {
      if (!Array.isArray(pair) || pair.length !== 2) throw new Error("a loadout mod group requires a key and list");
      uid(pair[0]); list(pair[1]); pair[1].forEach(uid);
    }
  }
}

export function createInventory(auth, config) {
  let unreleasedStoreItems = Boolean(config.unreleasedStoreItems);
  const counts = (item) => unreleasedStoreItems || !item.unreleased;
  const buildSets = () => new Map(Object.entries(storeItems.STORE_ITEMS).map(([build, items]) => [build, {
    items: items.filter(counts),
    byItem: new Map(items.map((item) => [item.item, item])),
    defaults: new Set(Object.values(buildPolicy.findBuild(build).customLoadouts.default)),
  }]));
  let builds = buildSets();
  /// Every build's store UIDs of a category; grants cover the builds the player may use.
  const categoryStores = (category) => [...new Set(Object.values(storeItems.STORE_ITEMS).flat()
    .filter((item) => item.category === category).map((item) => item.store))];

  function account(profileId) {
    const found = auth.findAccount(profileId);
    if (!found) throw new Error(`no player ${profileId}`);
    return found;
  }

  function build(appBuildId) {
    const found = builds.get(appBuildId);
    if (!found) throw new Error(`unknown client build ${appBuildId}`);
    return found;
  }

  function category(name) {
    if (!storeItems.CATEGORIES.includes(name)) throw new Error(`unknown store item category ${name}`);
    return name;
  }

  let unlockedCategories = new Set(config.unlocks ?? []);
  const promoItems = new Set(
    (config.promoItems ?? String(process.env.XD_PROMO_ITEMS ?? "").split(","))
      .map((uid) => String(uid).trim().toUpperCase())
      .filter(Boolean),
  );

  /// The store items of the build the player owns: their inventory, promo grants, and unlocked categories.
  function owned(profileId, appBuildId) {
    const id = account(profileId).id;
    const inventory = new Set(auth.inventory(id).map((entry) => entry.store_uid));
    const spent = new Set(auth.spentBoosterStock(id).map((row) => row.store_uid));
    return build(appBuildId).items.filter((item) => inventory.has(item.store)
      || promoItems.has(item.store)
      || (unlockedCategories.has(item.category) && !spent.has(item.store)));
  }

  /// How many of each item in the player's inventory they have.
  const quantities = (id) => new Map(auth.inventory(id).map(({ store_uid, quantity }) => [store_uid, quantity]));

  // The client owns native defaults without a store inventory grant (myIsDefault).
  function canUse(item, items) {
    return !item || (counts(item) && (item.default || items.includes(item)));
  }

  /// Item UIDs locked by an active Prestige track (empty when not prestiging).
  function prestigeLocked(profileId) {
    const raw = auth.prestigeState?.(profileId);
    if (!raw) return new Set();
    const state = JSON.parse(raw);
    if (!state.isPrestiging) return new Set();
    return new Set([...(state.lockedTrackGear ?? []), ...(state.lockedVaultGear ?? [])]);
  }

  return Object.freeze({
    owned,
    quantities: (profileId) => quantities(account(profileId).id),
    activateBooster(profileId, appBuildId, store) {
      const id = account(profileId).id;
      if (!BOOSTERS.has(store) || !build(appBuildId).items.some(item => item.store === store))
        throw new Error("Unknown or unavailable XP booster");
      const [kind, minutes] = BOOSTERS.get(store);
      auth.activateBooster(id, store, kind, minutes * 60_000, unlockedCategories.has("Boosters"));
      return { remaining: auth.boosters(id), stock: quantities(id).get(store) ?? Number(owned(id, appBuildId).some(item => item.store === store)) };
    },
    useBoosters(profileId, participation, weaponMs, factionMs) {
      const ms = [Number(weaponMs), Number(factionMs)];
      if (!/^[0-9A-F]{32}-[0-9]{1,39}$/u.test(participation)
        || ms.some(value => !Number.isSafeInteger(value) || value < 0 || value > 24 * 60 * 60_000))
        throw new Error("Invalid booster usage");
      auth.useBoosters(account(profileId).id, participation, ...ms);
      return {};
    },
    players: () => auth.listAccounts().map(({ id, username, kind, banned, central_banned, chat_banned_until, attachments_unlocked, discord_id, flagged_matches, flagged_kills, flagged_deaths, last_flagged_at }) => ({
      id, name: username, kind, discordId: discord_id, flaggedMatches: flagged_matches,
      flaggedKills: flagged_kills ?? 0,
      flaggedDeaths: flagged_deaths ?? 0,
      lastFlaggedAt: last_flagged_at ?? 0,
      banned: banned === 1 || central_banned === 1,
      localBanned: banned === 1,
      centralBanned: central_banned === 1,
      chatBannedUntil: chat_banned_until > auth.now() ? chat_banned_until : 0,
      attachmentsUnlocked: attachments_unlocked === 1,
    })),
    /// Per category: the player's own items and the category's items across all builds.
    summary(profileId) {
      const inventory = new Set(auth.inventory(account(profileId).id).map((entry) => entry.store_uid));
      return storeItems.CATEGORIES.map((name) => {
        const stores = categoryStores(name);
        return { category: name, owned: stores.filter((store) => inventory.has(store)).length, total: stores.length,
          everyone: unlockedCategories.has(name) };
      });
    },
    getUnlocks: () => ({ unlocks: [...unlockedCategories], categories: [...storeItems.CATEGORIES] }),
    setUnlocks(raw) {
      const text = String(raw ?? "").trim();
      if (!text || text.toLowerCase() === "none") {
        unlockedCategories = new Set();
      } else if (text.toLowerCase() === "all") {
        unlockedCategories = new Set(storeItems.CATEGORIES);
      } else {
        unlockedCategories = new Set(storeItems.parseUnlocks(text));
      }
      return { unlocks: [...unlockedCategories], categories: [...storeItems.CATEGORIES] };
    },
    applyProgressionPolicy(policy) {
      if (!policy || typeof policy !== "object") return;
      if (Array.isArray(policy.unlocks)) {
        unlockedCategories = new Set(policy.unlocks.filter((c) => storeItems.CATEGORIES.includes(c)));
      }
      if (typeof policy.unreleasedStoreItems === "boolean" && policy.unreleasedStoreItems !== unreleasedStoreItems) {
        unreleasedStoreItems = policy.unreleasedStoreItems;
        builds = buildSets();
      }
    },
    grant: (profileId, name) => auth.grantItems(account(profileId).id, categoryStores(category(name))),
    reset: (profileId) => auth.resetPlayer(account(profileId).id),
    remove: (profileId) => auth.deleteAccount(account(profileId).id),
    ban: (profileId, banned) => auth.setAccountBanned(account(profileId).id, banned),
    chatBan(profileId, hoursText) {
      if (!/^\d{1,5}$/u.test(hoursText)) throw new Error("hours must be a whole number; 0 bans until lifted");
      return { chatBannedUntil: auth.chatBan(account(profileId).id, Number(hoursText)) };
    },
    chatUnban: (profileId) => auth.chatUnban(account(profileId).id),
    setAttachmentsUnlocked: (profileId, unlocked) => auth.setAttachmentsUnlocked(account(profileId).id, unlocked),
    revoke: (profileId, name) => auth.revokeItems(account(profileId).id, categoryStores(category(name))),
    /// What the game server needs at join: owned store UIDs, the equipped cosmetics and the
    /// custom loadouts.
    player(profileId, appBuildId) {
      const items = owned(profileId, appBuildId);
      const { byItem, defaults } = build(appBuildId);
      const id = account(profileId).id;
      // A cosmetic or loadout with a store item the player no longer owns falls back to the default.
      // Custom loadouts containing prestige-locked items are preserved so players keep their setups;
      // equipping/saving prestige-locked gear is enforced separately.
      const cosmetics = auth.cosmetics(id, appBuildId)
        .filter(({ item }) => canUse(byItem.get(item), items));
      const loadouts = auth.loadouts(id, appBuildId).map(({ slot, loadout }) => {
        const repaired = normalizeLoadout(JSON.parse(loadout), byItem);
        const json = JSON.stringify(repaired);
        if (json !== loadout) auth.saveLoadout(profileId, appBuildId, slot, json);
        return [slot, repaired];
      })
        // A loadout whose only unusable items are unearned challenge rewards stays: the client shows it with
        // the items locked and the game server refuses to select it.
        .filter(([, loadout]) => loadoutItems(loadout).every((uid) => defaults.has(uid) || canUse(byItem.get(uid), items)
          || CHALLENGE_REWARDS.has(byItem.get(uid)?.store)));
      const ownedStores = new Set(items.map((item) => item.store));
      const challengeLocked = [...byItem.values()]
        .filter((item) => CHALLENGE_REWARDS.has(item.store) && !item.default && !ownedStores.has(item.store)).map((item) => item.item);
      const selected = auth.selectedLoadout(id, appBuildId);
      const boosters = auth.boosters(id);
      const stacks = [...quantities(id)].filter(([store, quantity]) => quantity > 1 && ownedStores.has(store));
      return { owned: items.map((item) => item.store), ...(stacks.length && { quantities: Object.fromEntries(stacks) }), ...(boosters.some(Boolean) && { boosters }), cosmetics: Object.fromEntries(cosmetics.map(({ slot, item }) => [slot, item])),
        loadouts: Object.fromEntries(loadouts), challengeLocked: [...new Set(challengeLocked)],
        customPlaylists: auth.customPlaylists(id, appBuildId),
        selectedLoadout: selected ? { [selected.kind]: selected.kind === "custom" ? Number(selected.value) : selected.value } : null };
    },
    /// Equips a cosmetic or a character's preferred outfit (slot outfit.<character GUID>). A
    /// store item must belong to the slot's category and be owned; other items (defaults that
    /// are no store items) pass.
    equip(profileId, appBuildId, slot, itemUid) {
      const category = slotCategory(slot);
      if (!/^[0-9A-F]{32}$/u.test(itemUid)) throw new Error("an item UID is 32 hex digits");
      const item = build(appBuildId).byItem.get(itemUid);
      if (category === "Badges" && !item && itemUid !== "0".repeat(32))
        throw new Error(`${itemUid} is no Badges item`);
      if (item) {
        if (item.category !== category) throw new Error(`${itemUid} is no ${category} item`);
        if (!canUse(item, owned(profileId, appBuildId))) throw new Error(`${itemUid} is not owned`);
      }
      auth.equip(account(profileId).id, appBuildId, slot, itemUid);
    },
    /// Remembers the loadout the player last selected: a custom slot index or a preset loadout UID.
    /// The game server restores it so the next world's loadout menu opens on the same tab.
    selectLoadout(profileId, appBuildId, kind, value) {
      build(appBuildId);
      if (kind === "custom") {
        const count = buildPolicy.findBuild(appBuildId).customLoadouts.count;
        if (!/^(?:0|[1-9]\d*)$/u.test(value) || !Number.isSafeInteger(Number(value)) || Number(value) >= count) throw new Error("a loadout index is out of range");
      } else if (kind === "preset") {
        if (!/^[0-9A-F]{32}$/u.test(value)) throw new Error("a preset loadout UID is 32 hex digits");
      } else {
        throw new Error("a selected loadout is custom or preset");
      }
      auth.selectLoadout(account(profileId).id, appBuildId, kind, value);
    },
    /// Remembers the playlists of the player's custom playlist: playlist UIDs separated by commas, or none.
    selectPlaylists(profileId, appBuildId, list) {
      build(appBuildId);
      const playlists = list === "none" ? [] : String(list).split(",");
      if (playlists.length > 64 || new Set(playlists).size !== playlists.length || !playlists.every((uid) => /^[0-9A-F]{32}$/u.test(uid)))
        throw new Error("a custom playlist is up to 64 different playlist UIDs");
      auth.selectPlaylists(account(profileId).id, appBuildId, playlists);
    },
    /// Saves the custom loadout at `index` (JSON in the game server's layout).
    saveLoadout(profileId, appBuildId, index, mode, json) {
      if (!["edit", "primary", "secondary"].includes(mode)) throw new Error("a loadout save mode is edit, primary or secondary");
      const { byItem, defaults } = build(appBuildId);
      const count = buildPolicy.findBuild(appBuildId).customLoadouts.count;
      if (!/^(?:0|[1-9]\d*)$/u.test(index) || !Number.isSafeInteger(Number(index)) || Number(index) >= count)
        throw new Error("a loadout index is out of range");
      let loadout;
      try { loadout = JSON.parse(json); } catch { throw new Error("a loadout is JSON"); }
      validateLoadout(loadout);
      const items = owned(profileId, appBuildId);
      const id = account(profileId).id;
      const slot = Number(index);
      const locked = prestigeLocked(id);
      const isOwned = (uid) => defaults.has(uid) || canUse(byItem.get(uid), items);
      if (mode !== "edit") {
        const item = loadout.loadout[mode].item;
        const stored = auth.loadoutWeapon(id, appBuildId, slot, mode, item);
        const previous = stored ? normalizeWeapon(JSON.parse(stored), byItem) : null;
        loadout.loadout[mode] = previous && weaponItems(previous).every((uid) => !locked.has(uid) && isOwned(uid))
          ? previous : { item, attachments: [], mods: [], texture: "" };
      }
      normalizeLoadout(loadout, byItem);
      let checkedItems = loadoutItems(loadout);
      const savedRows = auth.loadouts(id, appBuildId);
      const requiresOwnership = (uid, unchanged) => !unchanged
        || (!locked.has(uid) && !CHALLENGE_REWARDS.has(byItem.get(uid)?.store));
      if (mode !== "edit") {
        const saved = savedRows.find((row) => row.slot === slot);
        const current = saved && normalizeLoadout(JSON.parse(saved.loadout), byItem).loadout;
        const other = mode === "primary" ? "secondary" : "primary";
        const next = loadout.loadout;
        // A weapon swap can carry forward locked gear from an untouched slot.
        const sameWeapon = isDeepStrictEqual(next[other], current?.[other]);
        checkedItems = weaponItems(next[mode]).concat(
          weaponItems(next[other]).filter((uid) => requiresOwnership(uid, sameWeapon)),
          ["skill", "gadget"].filter((key) => requiresOwnership(next[key], next[key] === current?.[key])).map((key) => next[key]),
        );
      } else {
        // Duplicating or editing a loadout can carry forward locked gear already present in the player's saved loadouts.
        const existingItems = new Set(savedRows.flatMap((row) => loadoutItems(normalizeLoadout(JSON.parse(row.loadout), byItem))));
        checkedItems = checkedItems.filter((uid) => requiresOwnership(uid, existingItems.has(uid)));
      }
      for (const weapon of [loadout.loadout.primary, loadout.loadout.secondary]) {
        const item = byItem.get(weapon.item);
        if (item && item.category !== "Weapons") throw new Error(`${weapon.item} is no Weapons item`);
        for (const id of weapon.attachments.concat(weapon.mods.flatMap(([key, mods]) => [key, ...mods]))) {
          const mod = byItem.get(id);
          if (mod && !["WeaponSkins", "Reticles"].includes(mod.category)) throw new Error(`${id} is no weapon customization item`);
        }
      }
      const prestigeBlocked = checkedItems.find((uid) => locked.has(uid));
      if (prestigeBlocked) throw new Error(`${prestigeBlocked} is locked by prestige`);
      const missing = checkedItems.find((uid) => !isOwned(uid));
      if (missing) throw new Error(`${missing} is not owned`);
      auth.saveLoadout(id, appBuildId, slot, JSON.stringify(loadout));
      return loadout;
    },
  });
}
