import assert from "node:assert/strict";
import { test } from "node:test";
import { gunzipSync } from "node:zlib";
import storeItems from "../src/store-items.cjs";
import ubi from "../src/ubi.cjs";
import { createStoreService } from "../src/ubiservices/store.js";

const CATALOG_URL = new URL(`https://localhost/v1/spaces/${ubi.SPACE_ID}/items/all`);
const INVENTORY_URL = new URL(`https://localhost/v1/profiles/c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3/inventory?spaceId=${ubi.SPACE_ID}`);
const identity = (appBuildId) => ({ userId: "c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3", appBuildId });
const builds = Object.keys(storeItems.STORE_ITEMS);
const released = (build) => storeItems.STORE_ITEMS[build].filter((item) => !item.unreleased);

test("each build's catalog names its store items with the fields the SDK parser requires", () => {
  for (const build of builds) {
    const body = createStoreService({ unlocks: [] })("GET", CATALOG_URL, identity(build)).body;
    const { items } = JSON.parse(gunzipSync(Buffer.from(body.compressedItems, "base64")).toString("utf8"));
    assert.equal(items.length, released(build).length);
    assert.equal(new Set(items.map((item) => item.itemId)).size, items.length);
    for (const item of items) {
      assert.match(item.itemId, /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/u);
      assert.equal(item.spaceId, ubi.SPACE_ID);
      assert.ok(["Durable", "Consumable"].includes(item.type));
      for (const field of ["nameId", "lastModified"]) assert.equal(typeof item[field], "string");
      assert.equal(typeof item.revision, "number");
      assert.ok(Array.isArray(item.tags));
      assert.equal(item.duration, null);
    }
  }
});

test("players own only their build's store items of the categories the host unlocked", () => {
  const owned = (unlocks, who) =>
    createStoreService({ unlocks })("GET", INVENTORY_URL, who).body.items.map((item) => item.itemId);
  for (const build of builds) {
    assert.deepEqual(owned([], identity(build)), []);
    const badges = released(build).filter((item) => item.category === "Badges")
      .map((item) => storeItems.storeItemId(item.store));
    assert.deepEqual(owned(["Badges"], identity(build)), badges);
    assert.equal(owned(storeItems.CATEGORIES, identity(build)).length, released(build).length);
  }
  assert.deepEqual(owned(storeItems.CATEGORIES, null), []);
});

test("unreleased placeholders count only with the developer switch", () => {
  const owned = (unreleasedStoreItems) => createStoreService({ unlocks: storeItems.CATEGORIES, unreleasedStoreItems })(
    "GET", INVENTORY_URL, identity("s02_65")).body.items.length;
  assert.ok(storeItems.STORE_ITEMS.s02_65.some((item) => item.unreleased));
  assert.equal(owned(false), released("s02_65").length);
  assert.equal(owned(true), storeItems.STORE_ITEMS.s02_65.length);
});

test("store item IDs are the Windows GUID text of the store UID's in-memory bytes", () => {
  // The running Season 3 client keeps parsed inventory IDs in Windows GUID byte order.
  assert.equal(storeItems.storeItemId("071A892D671A9BB30002BAC9AB3B4207"), "671a9bb3-892d-071a-0742-3babc9ba0200");
});

test("unlock lists accept known categories only", () => {
  assert.deepEqual(storeItems.parseUnlocks(""), []);
  assert.deepEqual(storeItems.parseUnlocks(" Badges, Outfits ,Badges"), ["Badges", "Outfits"]);
  assert.throws(() => storeItems.parseUnlocks("Hats"), /Unknown store item categories: Hats/u);
});
