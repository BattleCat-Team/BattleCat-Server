import assert from "node:assert/strict";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { gunzipSync } from "node:zlib";
import { createAuthService } from "../src/auth/service.js";
import { createConsole } from "../src/console.js";
import { createInventory } from "../src/inventory.js";
import storeItems from "../src/store-items.cjs";
import ubi from "../src/ubi.cjs";
import { createStoreService } from "../src/ubiservices/store.js";

const CATALOG_URL = new URL(`https://localhost/v1/spaces/${ubi.SPACE_ID}/items/all`);
const INVENTORY_URL = new URL(`https://localhost/v1/profiles/c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3/inventory?spaceId=${ubi.SPACE_ID}`);
const builds = Object.keys(storeItems.STORE_ITEMS);
const released = (build) => storeItems.STORE_ITEMS[build].filter((item) => !item.unreleased);
const logger = { info() {} };

/// An account database with one player; returns the auth service and the player's profile ID.
function fixture(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival-store-"));
  const auth = createAuthService({ directory, mode: "open" });
  t.after(async () => {
    await auth.close();
    fs.rmSync(directory, { recursive: true, force: true });
  });
  auth.connect("StoreTester", "127.0.0.1");
  return { auth, profile: auth.listAccounts()[0].id };
}

test("each build's catalog names its store items with the fields the SDK parser requires", () => {
  for (const build of builds) {
    const body = createStoreService({}, null)("GET", CATALOG_URL, { userId: "x", appBuildId: build }).body;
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

test("players own their inventory and the categories unlocked for everyone", (t) => {
  const { auth, profile } = fixture(t);
  for (const build of builds) {
    const owned = (unlocks) => createInventory(auth, { unlocks }).owned(profile, build).map((item) => item.store);
    const category = (name) => released(build).filter((item) => item.category === name).map((item) => item.store);
    assert.deepEqual(owned([]), []);
    assert.deepEqual(owned(["Badges"]), category("Badges"));
    assert.equal(owned(storeItems.CATEGORIES).length, released(build).length);
  }
  const inventory = createInventory(auth, { unlocks: [] });
  inventory.grant(profile, "PlayerCards");
  for (const build of builds)
    assert.equal(inventory.owned(profile, build).length, released(build).filter((item) => item.category === "PlayerCards").length);
  const cards = inventory.summary(profile).find((entry) => entry.category === "PlayerCards");
  assert.deepEqual(cards, { category: "PlayerCards", owned: cards.total, total: cards.total, everyone: false });
  inventory.revoke(profile, "PlayerCards");
  assert.deepEqual(inventory.owned(profile, "main_1963"), []);
  assert.throws(() => inventory.grant(profile, "Hats"), /unknown store item category/u);
  assert.throws(() => inventory.owned("nobody", "main_1963"), /no player/u);
});

test("the UbiServices inventory lists the player's owned items", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: ["Badges"] });
  const service = createStoreService({}, inventory);
  const items = service("GET", INVENTORY_URL, { userId: profile, appBuildId: "main_1963" }).body.items;
  assert.deepEqual(items.map((item) => item.itemId),
    inventory.owned(profile, "main_1963").map((item) => storeItems.storeItemId(item.store)));
  assert.ok(items.every((item) => item.profileId === profile && item.quantity === 1));
  assert.deepEqual(service("GET", INVENTORY_URL, undefined).body, { items: [] });
});

test("unreleased placeholders count only with the developer switch", (t) => {
  const { auth, profile } = fixture(t);
  const owned = (unreleasedStoreItems) => createInventory(auth, { unlocks: storeItems.CATEGORIES, unreleasedStoreItems })
    .owned(profile, "s02_65").length;
  assert.ok(storeItems.STORE_ITEMS.s02_65.some((item) => item.unreleased));
  assert.equal(owned(false), released("s02_65").length);
  assert.equal(owned(true), storeItems.STORE_ITEMS.s02_65.length);
});

test("only owned store items of the slot's category can be equipped, per build", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const card = released("main_1963").find((item) => item.category === "PlayerCards").item;
  assert.throws(() => inventory.equip(profile, "main_1963", "playerCard", card), /is not owned/u);
  inventory.grant(profile, "PlayerCards");
  inventory.equip(profile, "main_1963", "playerCard", card);
  assert.throws(() => inventory.equip(profile, "main_1963", "pose", card), /is no Poses item/u);
  assert.throws(() => inventory.equip(profile, "main_1963", "hat", card), /unknown cosmetic slot/u);
  const unreleased = storeItems.STORE_ITEMS.main_1963.find((item) => item.unreleased && item.category === "Poses").item;
  inventory.grant(profile, "Poses");
  assert.throws(() => inventory.equip(profile, "main_1963", "pose", unreleased), /is not owned/u);
  const free = "0123456789ABCDEF0123456789ABCDEF"; // No store item: a default the client owns anyway.
  inventory.equip(profile, "main_1963", "pose", free);
  assert.deepEqual(inventory.player(profile, "main_1963").cosmetics, { playerCard: card, pose: free });
  assert.deepEqual(inventory.player(profile, "s02_65").cosmetics, {});
});

test("preferred outfits are kept per character; revoked items fall back to the default", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const outfit = released("main_1963").find((item) => item.category === "Outfits").item;
  const card = released("main_1963").find((item) => item.category === "PlayerCards").item;
  const deRosa = "outfit.75CD3A246160DE670002FE2E1349B63B";
  assert.throws(() => inventory.equip(profile, "main_1963", deRosa, outfit), /is not owned/u);
  assert.throws(() => inventory.equip(profile, "main_1963", deRosa, card), /is no Outfits item/u);
  assert.throws(() => inventory.equip(profile, "main_1963", "outfit.derosa", outfit), /unknown cosmetic slot/u);
  inventory.grant(profile, "Outfits");
  inventory.grant(profile, "PlayerCards");
  inventory.equip(profile, "main_1963", deRosa, outfit);
  inventory.equip(profile, "main_1963", "playerCard", card);
  assert.deepEqual(inventory.player(profile, "main_1963").cosmetics, { [deRosa]: outfit, playerCard: card });
  inventory.revoke(profile, "PlayerCards");
  assert.deepEqual(inventory.player(profile, "main_1963").cosmetics, { [deRosa]: outfit });
});

test("a reset empties the player's inventory and cosmetics; deleting removes the player", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: ["Badges"] });
  const card = released("main_1963").find((item) => item.category === "PlayerCards").item;
  inventory.grant(profile, "PlayerCards");
  inventory.equip(profile, "main_1963", "playerCard", card);
  auth.saveEntity({ profileId: profile, spaceId: ubi.SPACE_ID, type: "GeneralProfileSave", name: "GeneralProfileSave",
    tags: "[]", obj: "{}" });
  inventory.reset(profile);
  const badges = released("main_1963").filter((item) => item.category === "Badges").map((item) => item.store);
  assert.deepEqual(inventory.player(profile, "main_1963"), { owned: badges, cosmetics: {} });
  assert.equal(auth.listEntities(profile, ubi.SPACE_ID).length, 1, "a reset keeps the profile's saves");
  inventory.grant(profile, "PlayerCards");
  inventory.remove(profile);
  assert.deepEqual(auth.listAccounts(), []);
  assert.deepEqual(auth.listEntities(profile, ubi.SPACE_ID), []);
  assert.deepEqual(auth.inventory(profile), []);
  assert.throws(() => inventory.reset(profile), /no player/u);
});

test("the console answers one command per line on loopback", async (t) => {
  const { auth, profile } = fixture(t);
  const backendConsole = createConsole({ address: "127.0.0.1:20098", auth, config: { unlocks: [] }, logger });
  await new Promise((resolve) => backendConsole.server.listen(0, "127.0.0.1", resolve));
  t.after(() => backendConsole.server.close());
  const ask = (line) => new Promise((resolve, reject) => {
    const socket = net.connect(backendConsole.server.address().port, "127.0.0.1", () => socket.write(`${line}\n`));
    socket.setEncoding("utf8");
    socket.once("data", (answer) => { socket.end(); resolve(answer); });
    socket.once("error", reject);
  });
  assert.match(await ask("players"), new RegExp(`^ok .*"id":"${profile}","name":"StoreTester"`, "u"));
  assert.equal(await ask(`grant ${profile} PlayerCards`), "ok {}\n");
  const player = JSON.parse((await ask(`player ${profile} main_1963`)).slice(3));
  assert.equal(player.owned.length, released("main_1963").filter((item) => item.category === "PlayerCards").length);
  assert.match(await ask(`grant ${profile} Hats`), /^error unknown store item category Hats/u);
  assert.match(await ask("grant"), /^error grant takes 2 arguments/u);
  assert.match(await ask("drop everything"), /^error unknown command/u);
  assert.match(await ask("delete nobody"), /^error no player nobody/u);
  assert.throws(() => createConsole({ address: "0.0.0.0:20098", auth, config: {}, logger }), /loopback/u);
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
