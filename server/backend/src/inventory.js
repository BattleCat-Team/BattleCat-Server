// Store ownership and equipped cosmetics per player, as UbiServices kept them: each profile
// has an inventory of store items; the host can grant whole categories to one player or unlock
// them for every player (server.ini [Unlocks]). Unreleased placeholders count only with
// server.ini [Developer] UnreleasedStoreItems. docs/store.md.
import storeItems from "./store-items.cjs";

/// Cosmetic slots the client equips through the game server, and the store category an item
/// of the slot belongs to.
export const SLOTS = Object.freeze({ pose: "Poses", playerCard: "PlayerCards", emojiPack: "EmojiPacks" });
/// A character's preferred outfit is kept under this prefix and the character's GUID.
const OUTFIT = "outfit.";

/// The store category of a cosmetic slot.
function slotCategory(slot) {
  if (Object.hasOwn(SLOTS, slot)) return SLOTS[slot];
  if (slot.startsWith(OUTFIT) && /^[0-9A-F]{32}$/u.test(slot.slice(OUTFIT.length))) return "Outfits";
  throw new Error(`unknown cosmetic slot ${slot}`);
}

/// `auth`: the account store; `config.unlocks`: categories every player owns.
export function createInventory(auth, config) {
  const counts = (item) => config.unreleasedStoreItems || !item.unreleased;
  const builds = new Map(Object.entries(storeItems.STORE_ITEMS).map(([build, items]) => [build, {
    items: items.filter(counts),
    byItem: new Map(items.map((item) => [item.item, item])),
  }]));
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

  /// The store items of the build the player owns: their inventory and the unlocked categories.
  function owned(profileId, appBuildId) {
    const inventory = new Set(auth.inventory(account(profileId).id).map((entry) => entry.store_uid));
    return build(appBuildId).items.filter((item) => config.unlocks.includes(item.category) || inventory.has(item.store));
  }

  return Object.freeze({
    owned,
    players: () => auth.listAccounts().map(({ id, username, kind, banned }) => ({ id, name: username, kind, banned: banned === 1 })),
    /// Per category: the player's own items and the category's items across all builds.
    summary(profileId) {
      const inventory = new Set(auth.inventory(account(profileId).id).map((entry) => entry.store_uid));
      return storeItems.CATEGORIES.map((name) => {
        const stores = categoryStores(name);
        return { category: name, owned: stores.filter((store) => inventory.has(store)).length, total: stores.length,
          everyone: config.unlocks.includes(name) };
      });
    },
    grant: (profileId, name) => auth.grantItems(account(profileId).id, categoryStores(category(name))),
    /// Back to a new profile's state: no own items and only default cosmetics.
    reset: (profileId) => auth.resetPlayer(account(profileId).id),
    /// Deletes the player; signing in again with the name creates a new profile.
    remove: (profileId) => auth.deleteAccount(account(profileId).id),
    revoke: (profileId, name) => auth.revokeItems(account(profileId).id, categoryStores(category(name))),
    /// What the game server needs at join: owned store UIDs and the equipped cosmetics.
    player(profileId, appBuildId) {
      const items = owned(profileId, appBuildId);
      const { byItem } = build(appBuildId);
      // A store item the player no longer owns falls back to the default.
      const cosmetics = auth.cosmetics(account(profileId).id, appBuildId)
        .filter(({ item }) => !byItem.has(item) || items.includes(byItem.get(item)));
      return { owned: items.map((item) => item.store), cosmetics: Object.fromEntries(cosmetics.map(({ slot, item }) => [slot, item])) };
    },
    /// Equips a cosmetic or a character's preferred outfit (slot outfit.<character GUID>). A
    /// store item must belong to the slot's category and be owned; other items (defaults that
    /// are no store items) pass.
    equip(profileId, appBuildId, slot, itemUid) {
      const category = slotCategory(slot);
      if (!/^[0-9A-F]{32}$/u.test(itemUid)) throw new Error("an item UID is 32 hex digits");
      const item = build(appBuildId).byItem.get(itemUid);
      if (item) {
        if (item.category !== category) throw new Error(`${itemUid} is no ${category} item`);
        if (!owned(profileId, appBuildId).includes(item)) throw new Error(`${itemUid} is not owned`);
      }
      auth.equip(account(profileId).id, appBuildId, slot, itemUid);
    },
  });
}
