// Store catalog and inventory for the authenticated client build.
import { createHash } from "node:crypto";
import { gzipSync } from "node:zlib";
import buildPolicy from "../build-policy.cjs";
import storeItems from "../store-items.cjs";
import ubi from "../ubi.cjs";

// A fixed date keeps the catalog unchanged across server starts.
const CATALOG_DATE = ubi.ubiTime(Date.UTC(2025, 5, 3));
const CATALOG = /^\/v\d+\/spaces\/[^/]+\/(items|offers)\/all$/u;
const INVENTORY = /^\/v\d+\/profiles\/[^/]+\/inventory$/u;

/// The catalog parser requires every field but maximumQuantity and the visibility dates. The rewards
/// track finds a reward's name, rarity and preview through `content` items that name their game item.
function catalogItem(item, rewardsTrack) {
  return {
    itemId: storeItems.storeItemId(item.store), spaceId: ubi.SPACE_ID,
    type: rewardsTrack ? "content" : item.category === "Boosters" ? "Consumable" : "Durable", nameId: item.path, duration: null,
    revision: 1, lastModified: CATALOG_DATE, tags: [], obj: rewardsTrack ? { uid: item.item } : null, localizations: {}, assets: {},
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

export function createStoreService(config, inventory, rewards = null) {
  const catalogs = new Map(Object.entries(storeItems.STORE_ITEMS).map(([build, items]) => [build,
    catalog("items", items.filter((item) => config.unreleasedStoreItems || !item.unreleased)
      .map((item) => catalogItem(item, buildPolicy.findBuild(build).rewardsTrack)))]));
  const empty = catalog("items", []);
  const offers = catalog("offers", []);
  return function storeService(method, url, identity) {
    if (method !== "GET") return null;
    const kind = CATALOG.exec(url.pathname)?.[1];
    if (kind) return kind === "offers" ? offers : identity ? catalogs.get(identity.appBuildId) : empty;
    if (!INVENTORY.test(url.pathname)) return null;
    if (!identity) return { status: 200, body: { items: [] } };
    // Asked first: it gives rewards that are due.
    const progress = Object.entries(rewards?.player(identity.userId, identity.appBuildId)?.progress ?? {});
    const quantities = inventory.quantities(identity.userId);
    const owned = inventory.owned(identity.userId, identity.appBuildId).map(({ store }) => [store, quantities.get(store) ?? 1]);
    return { status: 200, body: { items: [...owned, ...progress].map(([store, quantity]) => ({
      itemId: storeItems.storeItemId(store), spaceId: ubi.SPACE_ID, profileId: identity.userId, quantity,
      lastModified: CATALOG_DATE,
    })) } };
  };
}
