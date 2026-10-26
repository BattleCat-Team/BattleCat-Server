// UbiServices store: the catalog of the client build's store items and each player's inventory
// (src/inventory.js). The menu's ownership comes from the game server (docs/store.md); the
// inventory lists the same items so the SDK's view agrees.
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

/// `config.unreleasedStoreItems`: whether unreleased placeholder items are listed.
export function createStoreService(config, inventory) {
  const catalogs = new Map(Object.entries(storeItems.STORE_ITEMS).map(([build, items]) => [build,
    catalog("items", items.filter((item) => config.unreleasedStoreItems || !item.unreleased).map(catalogItem))]));
  const empty = catalog("items", []);
  const offers = catalog("offers", []);
  return function storeService(method, url, identity) {
    if (method !== "GET") return null;
    const kind = CATALOG.exec(url.pathname)?.[1];
    if (kind) return kind === "offers" ? offers : identity ? catalogs.get(identity.appBuildId) : empty;
    if (!INVENTORY.test(url.pathname)) return null;
    return { status: 200, body: { items: identity ? inventory.owned(identity.userId, identity.appBuildId).map((item) => ({
      itemId: storeItems.storeItemId(item.store), spaceId: ubi.SPACE_ID, profileId: identity.userId, quantity: 1,
      lastModified: CATALOG_DATE,
    })) : [] } };
  };
}
