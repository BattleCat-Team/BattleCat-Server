// UbiServices store: the catalog of the client build's store items and each player's inventory.
// The menu's ownership comes from the game server (docs/store.md); the inventory lists the same
// items so the SDK's view agrees. The host unlocks whole categories (server.ini [Unlocks]).
import { createHash } from "node:crypto";
import { gzipSync } from "node:zlib";
import storeItems from "../store-items.cjs";
import ubi from "../ubi.cjs";

// A fixed date keeps the catalog unchanged across server starts.
const CATALOG_DATE = ubi.ubiTime(Date.UTC(2025, 5, 3));
const CATALOG = /^\/v\d+\/spaces\/[^/]+\/(items|offers)\/all$/u;
const INVENTORY = /^\/v\d+\/profiles\/[^/]+\/inventory$/u;

/// The catalog parser requires every field but maximumQuantity and the visibility dates.
function catalogItem(item) {
  return {
    itemId: storeItems.storeItemId(item.store), spaceId: ubi.SPACE_ID,
    type: item.category === "Boosters" ? "Consumable" : "Durable", nameId: item.path, duration: null,
    revision: 1, lastModified: CATALOG_DATE, tags: [], obj: null, localizations: {}, assets: {},
  };
}

/// Catalog data is base64 gzip of an object whose items/offers member is an array.
function catalog(kind, entries) {
  const payload = JSON.stringify({ [kind]: entries });
  return { status: 200, body: {
    [kind === "items" ? "compressedItems" : "compressedOffers"]: gzipSync(Buffer.from(payload, "utf8")).toString("base64"),
    lastModified: CATALOG_DATE,
    sha256: createHash("sha256").update(payload, "utf8").digest("hex"),
    md5: createHash("md5").update(payload, "utf8").digest("hex"),
  } };
}

/// `config.unlocks`: the categories every player owns; `config.unreleasedStoreItems`: whether
/// unreleased placeholder items count.
export function createStoreService(config) {
  const builds = new Map(Object.entries(storeItems.STORE_ITEMS).map(([build, all]) => {
    const items = all.filter((item) => config.unreleasedStoreItems || !item.unreleased);
    return [build, {
      items: catalog("items", items.map(catalogItem)),
      owned: items.filter((item) => config.unlocks.includes(item.category)).map((item) => storeItems.storeItemId(item.store)),
    }];
  }));
  const empty = { items: catalog("items", []), owned: [] };
  const offers = catalog("offers", []);
  return function storeService(method, url, identity) {
    if (method !== "GET") return null;
    const kind = CATALOG.exec(url.pathname)?.[1];
    const isInventory = INVENTORY.test(url.pathname);
    if (!kind && !isInventory) return null;
    const build = identity ? builds.get(identity.appBuildId) : empty;
    if (kind) return kind === "items" ? build.items : offers;
    return { status: 200, body: { items: build.owned.map((itemId) => ({
      itemId, spaceId: ubi.SPACE_ID, profileId: identity.userId, quantity: 1, lastModified: CATALOG_DATE,
    })) } };
  };
}
