import assert from "node:assert/strict";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { gunzipSync } from "node:zlib";
import { DatabaseSync } from "node:sqlite";
import { createAuthService } from "../src/auth/service.js";
import { createConsole } from "../src/console.js";
import { createInventory } from "../src/inventory.js";
import storeItems from "../src/store-items.cjs";
import ubi from "../src/ubi.cjs";
import { createStoreService } from "../src/ubiservices/store.js";

const CATALOG_URL = new URL(`https://localhost/v1/spaces/${ubi.SPACE_ID}/items/all`);
const INVENTORY_URL = new URL(`https://localhost/v1/profiles/c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3/inventory?spaceId=${ubi.SPACE_ID}`);
const builds = Object.keys(storeItems.STORE_ITEMS);
const CHALLENGE_REWARDS = new Set(JSON.parse(fs.readFileSync(new URL("../../../data/content/progression.json", import.meta.url), "utf8"))
  .legacyChallenges.flatMap(({ rewardStoreUids }) => rewardStoreUids));
const released = (build) => storeItems.STORE_ITEMS[build].filter((item) => !item.unreleased);
const logger = { info() {} };

function customLoadout(primary = "6ACD23B05EDFC6A500033109DC46488C") {
  const empty = "00000000000000000000000000000000";
  const text = () => ({ id: empty, text: "", number: 0 });
  const weapon = (item) => ({ item, attachments: [], mods: [], texture: "" });
  return { name: "Two  words", unknown: [-1, -1], loadout: {
    title: text(), description: text(), primary: weapon(primary), secondary: weapon("694566366196C7620002DF68CCF14EE3"),
    skill: "F34855CA5A9D5DDC00024A64CE37E5EB", gadget: "5C421F5C5FCDF4600002D876115C6466",
  } };
}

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

test("XP boosters spend stock once and only deduct reported match time", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: ["Boosters"] });
  const build = "main_1963";
  const weapon = "41923D23FF2FF84EF001EC208D607E8D";
  const battlePass = "41B22E72C7402233E3E2CE72162DEEA6";
  assert.throws(() => inventory.activateBooster(profile, build, battlePass), /unavailable/u);
  assert.deepEqual(inventory.activateBooster(profile, build, weapon), { remaining: [1_200_000, 0], stock: 0 });
  assert.throws(() => inventory.activateBooster(profile, build, weapon), /not owned/u);
  assert.deepEqual(inventory.player(profile, build).boosters, [1_200_000, 0]);
  const participation = "0123456789ABCDEF0123456789ABCDEF-1";
  inventory.useBoosters(profile, participation, 15_000, 0);
  inventory.useBoosters(profile, participation, 15_000, 0);
  assert.deepEqual(inventory.player(profile, build).boosters, [1_185_000, 0]);
  inventory.reset(profile);
  assert.equal(inventory.player(profile, build).boosters, undefined);
});

test("each build's catalog names its store items with the fields the SDK parser requires", () => {
  for (const build of builds) {
    const body = createStoreService({}, null)("GET", CATALOG_URL, { userId: "x", appBuildId: build }).body;
    const { items } = JSON.parse(gunzipSync(Buffer.from(body.compressedItems, "base64")).toString("utf8"));
    assert.equal(items.length, released(build).length);
    assert.equal(new Set(items.map((item) => item.itemId)).size, items.length);
    for (const item of items) {
      assert.match(item.itemId, /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/u);
      assert.equal(item.spaceId, ubi.SPACE_ID);
      // Season 3's rewards track finds a reward's game item through its catalog item.
      if (build === "main_1963") assert.ok(item.type === "content" && /^[0-9A-F]{32}$/u.test(item.obj.uid));
      else assert.ok(["Durable", "Consumable"].includes(item.type) && item.obj === null);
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

test("a banned player is listed as banned until unbanned", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const banned = () => inventory.players().find((player) => player.id === profile).banned;
  inventory.ban(profile, true);
  assert.equal(banned(), true);
  inventory.ban(profile, false);
  assert.equal(banned(), false);
  assert.throws(() => inventory.ban("nobody", true), /no player/u);
});

test("a chat ban runs for its hours or until lifted", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const until = () => inventory.players().find((player) => player.id === profile).chatBannedUntil;
  assert.equal(until(), 0);
  assert.deepEqual(inventory.chatBan(profile, "24"), { chatBannedUntil: auth.now() + 86400 });
  assert.equal(until(), auth.now() + 86400);
  inventory.chatUnban(profile);
  assert.equal(until(), 0);
  inventory.chatBan(profile, "0");
  assert.equal(new Date(until() * 1000).getUTCFullYear(), 9999);
  assert.equal(inventory.players().find((player) => player.id === profile).banned, false);
  for (const hours of ["", "-1", "1.5", "day"]) assert.throws(() => inventory.chatBan(profile, hours), /whole number/u);
  assert.throws(() => inventory.chatBan("nobody", "1"), /no player/u);
});

test("flagged matches stay with the player and count once each", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const report = { kills: 20, deaths: 3, flags: [{ kind: "spinning", text: "spun" }] };
  auth.addPlayerFlags(profile, "match", report);
  auth.addPlayerFlags(profile, "match", { ...report, kills: 25 });
  assert.equal(inventory.players().find((player) => player.id === profile).flaggedMatches, 1);
  assert.equal(inventory.players().find((player) => player.id === profile).flaggedKills, 25);
  assert.equal(inventory.players().find((player) => player.id === profile).flaggedDeaths, 3);
  const [flagged] = auth.playerFlags(profile);
  assert.deepEqual([flagged.matchId, flagged.kills, flagged.flags], ["match", 25, report.flags]);

  // Legacy ground-detection (flying) cleanup removes flying-only rows and strips flying from mixed rows.
  auth.addPlayerFlags(profile, "flying-only", { kills: 5, deaths: 10, flags: [{ kind: "flying", text: "stayed without ground" }] });
  auth.addPlayerFlags(profile, "mixed", { kills: 30, deaths: 5, flags: [{ kind: "flying", text: "stayed without ground" }, { kind: "headshots", text: "90%" }] });
  assert.deepEqual(auth.clearFlyingOnlyFlags(), { removed: 1, updated: 1 });
  assert.equal(auth.playerFlags(profile).length, 2);
  assert.deepEqual(auth.playerFlags(profile).find((f) => f.matchId === "mixed").flags, [{ kind: "headshots", text: "90%" }]);

  // Dismiss single flag, then clear remaining flags.
  assert.equal(auth.clearPlayerFlags(profile, "mixed"), 1);
  assert.equal(auth.playerFlags(profile).length, 1);
  assert.equal(auth.clearPlayerFlags(profile), 1);
  assert.equal(auth.playerFlags(profile).length, 0);
  assert.equal(inventory.players().find((player) => player.id === profile).flaggedMatches, 0);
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
  const outfit = released("main_1963").find((item) => item.category === "Outfits" && !item.default).item;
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

test("custom loadouts name only owned store items and are kept per build", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const weapon = released("main_1963").find((item) => item.category === "Weapons" && !item.default && !CHALLENGE_REWARDS.has(item.store)).item;
  const loadout = customLoadout;
  const m4a1 = "6ACD23B05EDFC6A500033109DC46488C";
  inventory.saveLoadout(profile, "main_1963", "0", "edit", JSON.stringify(loadout(m4a1)));
  assert.throws(() => inventory.saveLoadout(profile, "main_1963", "1", "edit", JSON.stringify(loadout(weapon))), /is not owned/u);
  for (const index of ["-1", "10", "01", "1.5", "9999999999999999999999"])
    assert.throws(() => inventory.saveLoadout(profile, "main_1963", index, "edit", "{}"), /index is out of range/u);
  assert.throws(() => inventory.saveLoadout(profile, "main_1963", "1", "edit", "[]"), /loadout object/u);
  const invalid = loadout(m4a1);
  invalid.loadout.primary.attachments = Array(9).fill(m4a1);
  assert.throws(() => inventory.saveLoadout(profile, "main_1963", "1", "edit", JSON.stringify(invalid)), /at most 8/u);
  inventory.grant(profile, "Weapons");
  inventory.saveLoadout(profile, "main_1963", "1", "edit", JSON.stringify(loadout(weapon)));
  assert.deepEqual(inventory.player(profile, "main_1963").loadouts, { 0: loadout(m4a1), 1: loadout(weapon) });
  assert.deepEqual(inventory.player(profile, "s02_65").loadouts, {});
  inventory.revoke(profile, "Weapons");
  assert.deepEqual(inventory.player(profile, "main_1963").loadouts, { 0: loadout(m4a1) }, "a revoked weapon's loadout falls back");
  inventory.reset(profile);
  assert.deepEqual(inventory.player(profile, "main_1963").loadouts, {});
});

for (const build of builds) {
  test(`weapons locked by challenges can be replaced one at a time in ${build}`, (t) => {
    const { auth, profile } = fixture(t);
    const inventory = createInventory(auth, { unlocks: [] });
    const entry = customLoadout();
    const save = (slot, mode, value) => inventory.saveLoadout(profile, build, slot, mode, JSON.stringify(value));
    const challengeWeapon = (name) => released(build).find((item) => item.name === name && CHALLENGE_REWARDS.has(item.store)).item;
    const p90 = challengeWeapon("P90");
    const burstPistol = challengeWeapon("93R");
    const neverSaved = released(build).find((item) => item.category === "Weapons" && CHALLENGE_REWARDS.has(item.store) && ![p90, burstPistol].includes(item.item)).item;
    const locked = customLoadout(p90);
    locked.loadout.secondary.item = burstPistol;
    inventory.grant(profile, "Weapons");
    save("0", "edit", locked);
    assert.ok(!inventory.player(profile, build).challengeLocked.includes(p90));
    inventory.revoke(profile, "Weapons");
    const player = inventory.player(profile, build);
    assert.deepEqual(player.loadouts, { 0: locked });
    assert.ok(player.challengeLocked.includes(p90));
    assert.ok(player.challengeLocked.includes(burstPistol));
    assert.throws(() => save("0", "primary", locked), /is not owned/u);
    assert.throws(() => save("1", "edit", customLoadout(neverSaved)), /is not owned/u);
    const repair = structuredClone(locked);
    repair.loadout.primary = entry.loadout.primary;
    assert.throws(() => save("1", "primary", repair), /is not owned/u);
    assert.deepEqual(save("1", "edit", locked), locked, "a copy keeps the locked weapons of a saved loadout");
    assert.deepEqual(save("0", "primary", repair), repair);
    assert.deepEqual(save("0", "secondary", entry), entry);
    assert.deepEqual(inventory.player(profile, build).loadouts, { 0: entry, 1: locked });
  });
}

test("a weapon swap preserves the other weapon while it is locked by prestige", (t) => {
  const { auth, profile } = fixture(t);
  const build = "main_1963";
  const acr = "6ACD23B05EDFC45A000330FD32B42D10";
  let state = null;
  const inventory = createInventory({ ...auth, prestigeState: () => state }, { unlocks: ["Weapons"] });
  const entry = customLoadout(acr);
  const save = (mode) => inventory.saveLoadout(profile, build, "0", mode, JSON.stringify(entry));
  save("edit");
  state = JSON.stringify({ isPrestiging: true, lockedTrackGear: [acr] });
  assert.throws(() => save("primary"), /locked by prestige/u);
  assert.deepEqual(save("secondary"), entry);
});

test("native default weapons and outfits work without grants while locked items still require ownership", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const [famas, g36k, acr] = ["F0F399BA62BCC8700002BDDE3A3F63E5", "6945663662559D1C0002BC94AE29C372", "6ACD23B05EDFC45A000330FD32B42D10"];
  for (const [index, weapon] of [famas, g36k].entries()) {
    assert.equal(storeItems.STORE_ITEMS.main_1963.find((item) => item.item === weapon).default, true);
    inventory.saveLoadout(profile, "main_1963", String(index), "edit", JSON.stringify(customLoadout(weapon)));
  }
  assert.throws(() => inventory.saveLoadout(profile, "main_1963", "2", "edit", JSON.stringify(customLoadout(acr))), /is not owned/u);
  const outfit = released("main_1963").find((item) => item.category === "Outfits" && item.default);
  const slot = "outfit.75CD3A246160DE670002FE2E1349B63B";
  inventory.equip(profile, "main_1963", slot, outfit.item);
  inventory.revoke(profile, "Weapons");
  assert.deepEqual(inventory.player(profile, "main_1963").loadouts, { 0: customLoadout(famas), 1: customLoadout(g36k) });
  assert.deepEqual(inventory.player(profile, "main_1963").cosmetics, { [slot]: outfit.item });
  assert.deepEqual(auth.inventory(profile), [], "native defaults need no persistent inventory grant");
  assert.deepEqual(inventory.owned(profile, "main_1963"), [], "the inventory still lists granted items only");
});

test("weapon selection restores its own attachments per loadout and slot instead of carrying the previous weapon's", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const m4 = "6ACD23B05EDFC6A500033109DC46488C";
  const g36 = "6945663662559D1C0002BC94AE29C372";
  const diceros = "F0F399BA62BCA1B20002BD8E3AFC5D1C";
  const mag = "6ACD23B05ECD8EBA000331A497962FB7";
  const optic = "6ACD23B05FCE7DD10003210DA8CCB4BE";
  const pistolMag = "6945663662F2CE0A0002D3A52A5E63DD";
  const save = (entry, mode = "edit", index = "0") => inventory.saveLoadout(profile, "main_1963", index, mode, JSON.stringify(entry));
  const first = customLoadout(m4);
  first.loadout.primary.attachments = [mag];
  first.loadout.secondary.attachments = [pistolMag];
  save(first);
  // This is the old bug: the raw operation changes only the UID and carries the old list.
  const switchTo = (current, role, item) => ({ ...current, loadout: { ...current.loadout, [role]: { ...current.loadout[role], item } } });
  const second = save(switchTo(first, "primary", g36), "primary");
  assert.deepEqual(second.loadout.primary, { item: g36, attachments: [], mods: [], texture: "" });
  assert.deepEqual(second.loadout.secondary, first.loadout.secondary);
  second.loadout.primary.attachments = [optic];
  save(second);
  const restored = save(switchTo(second, "primary", m4), "primary");
  assert.deepEqual(restored, first);
  const restoredG36 = save(switchTo(restored, "primary", g36), "primary");
  assert.deepEqual(restoredG36.loadout.primary.attachments, [optic]);
  const sidearm = save(switchTo(restoredG36, "secondary", diceros), "secondary");
  assert.deepEqual(sidearm.loadout.secondary.attachments, []);
  assert.deepEqual(sidearm.loadout.primary, restoredG36.loadout.primary);
  const m9 = save(switchTo(sidearm, "secondary", first.loadout.secondary.item), "secondary");
  assert.deepEqual(m9.loadout.secondary, first.loadout.secondary);
  assert.deepEqual(save(first, "primary", "1").loadout.primary.attachments, [], "another custom loadout has its own setup");
  // Paste/rename operations carry an intentional complete configuration and do not restore an older one.
  const pasted = switchTo(m9, "primary", m4);
  pasted.loadout.primary.attachments = [optic];
  assert.deepEqual(save(pasted).loadout.primary.attachments, [optic]);
  assert.throws(() => save(first, "gadget"), /save mode/u);
  inventory.reset(profile);
  assert.equal(auth.loadoutWeapon(profile, "main_1963", 0, "primary", m4), undefined);
});

test("a new attachment replaces the previous attachment in the same native weapon socket", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: ["Weapons"] });
  const suppressor = "6ACD23B05FB814AD00031ECF77EBB332";
  const replacement = "6945663664B02C170009B980D6E4B8D7";
  const optic = "6ACD23B05ED6C69A0005AB816708A5BF";
  const magazine = "6945663662F2CE0A0002D3A52A5E63DD";
  for (const build of builds) {
    const entry = customLoadout();
    entry.loadout.secondary.attachments = [suppressor, optic, magazine];
    const save = (value) => inventory.saveLoadout(profile, build, "0", "edit", JSON.stringify(value));
    save(entry);
    entry.loadout.secondary.attachments.push(replacement);
    entry.loadout.secondary.mods = [[suppressor, []], [optic, []]];
    const accepted = save(entry);
    assert.deepEqual(accepted.loadout.secondary.attachments, [optic, magazine, replacement]);
    assert.deepEqual(accepted.loadout.secondary.mods, [[optic, []]]);
    assert.deepEqual(accepted.loadout.primary, entry.loadout.primary);
    assert.deepEqual(inventory.player(profile, build).loadouts[0], accepted);
    // Choosing the original attachment again replaces the newer one too.
    accepted.loadout.secondary.attachments.push(suppressor);
    assert.deepEqual(save(accepted).loadout.secondary.attachments, [optic, magazine, suppressor]);
  }
});

test("old conflicting sockets are repaired in active and inactive weapon setups", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: ["Weapons"] });
  const entry = customLoadout();
  const suppressor = "6ACD23B05FB814AD00031ECF77EBB332";
  const replacement = "6945663664B02C170009B980D6E4B8D7";
  entry.loadout.secondary.attachments = [suppressor, replacement];
  for (const build of builds) {
    auth.saveLoadout(profile, build, 0, JSON.stringify(entry));
    const repaired = inventory.player(profile, build).loadouts[0];
    assert.deepEqual(repaired.loadout.secondary.attachments, [replacement]);
    assert.deepEqual(JSON.parse(auth.loadouts(profile, build)[0].loadout), repaired);
    // Restore an old setup that was inactive during the active-loadout repair.
    auth.saveLoadout(profile, build, 0, JSON.stringify(entry));
    const other = structuredClone(entry);
    other.loadout.secondary.item = "F0F399BA62BCA1B20002BD8E3AFC5D1C";
    inventory.saveLoadout(profile, build, "0", "secondary", JSON.stringify(other));
    const restored = inventory.saveLoadout(profile, build, "0", "secondary", JSON.stringify(entry));
    assert.deepEqual(restored.loadout.secondary, repaired.loadout.secondary);
  }
});

test("a camo selection replaces the previous skin, preserving the other weapon and physical attachments", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: ["WeaponSkins"] });
  for (const build of builds) {
    const skins = released(build).filter((item) => item.category === "WeaponSkins" && item.path.startsWith("item/w_mod_skin_ar002_"));
    const [first, second] = skins.map((item) => item.item);
    assert.ok(first && second);
    const entry = customLoadout();
    const optic = "6ACD23B05FCE7DD10003210DA8CCB4BE";
    entry.loadout.primary.attachments = [optic, first];
    const save = () => inventory.saveLoadout(profile, build, "0", "edit", JSON.stringify(entry));
    save();
    const secondary = structuredClone(entry.loadout.secondary);
    for (let i = 0; i < 12; i++) {
      const skin = i % 2 ? first : second;
      entry.loadout.primary.attachments.push(skin);
      entry.loadout.primary.mods = [[optic, []], [skin === first ? second : first, []]];
      const accepted = save();
      assert.deepEqual(accepted.loadout.primary.attachments, [optic, skin]);
      assert.deepEqual(accepted.loadout.primary.mods, [[optic, []]]);
      assert.deepEqual(accepted.loadout.secondary, secondary);
      assert.deepEqual(inventory.player(profile, build).loadouts[0], accepted);
      entry.loadout = accepted.loadout;
    }
    const locked = createInventory(auth, { unlocks: [] });
    const unavailable = skins.find((item) => !item.default).item;
    entry.loadout.primary.attachments.push(unavailable);
    assert.throws(() => locked.saveLoadout(profile, build, "0", "edit", JSON.stringify(entry)), /is not owned/u);
  }
});

test("old duplicate skins are repaired on load and when restoring an inactive weapon setup", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: ["WeaponSkins"] });
  const famas = "F0F399BA62BCC8700002BDDE3A3F63E5";
  const pyroclastic = "1D0A189865BAC6320004E78F0816594E";
  const glacial = "FF2B9A2D65F37B550004A492D1FDEEA6";
  const optic = "6ACD23B05FCE7DD10003210DA8CCB4BE";
  const corrupt = customLoadout(famas);
  corrupt.loadout.primary.attachments = [optic, pyroclastic, glacial];
  auth.saveLoadout(profile, "main_1963", 0, JSON.stringify(corrupt));
  const repaired = inventory.player(profile, "main_1963").loadouts[0];
  assert.deepEqual(repaired.loadout.primary.attachments, [optic, glacial]);
  assert.deepEqual(JSON.parse(auth.loadouts(profile, "main_1963")[0].loadout), repaired);
  assert.deepEqual(JSON.parse(auth.loadoutWeapon(profile, "main_1963", 0, "primary", famas)), repaired.loadout.primary);
  // An inactive setup written by the old implementation is repaired before it is restored.
  auth.saveLoadout(profile, "main_1963", 0, JSON.stringify(corrupt));
  const m4 = customLoadout();
  inventory.saveLoadout(profile, "main_1963", "0", "primary", JSON.stringify(m4));
  const restored = inventory.saveLoadout(profile, "main_1963", "0", "primary", JSON.stringify(customLoadout(famas)));
  assert.deepEqual(restored.loadout.primary, repaired.loadout.primary);
});

test("weapon setup history is bounded and a refused save leaves the current loadout unchanged", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const weapon = (index) => index.toString(16).toUpperCase().padStart(32, "0");
  for (let index = 1; index <= 64; index++)
    inventory.saveLoadout(profile, "main_1963", "0", "edit", JSON.stringify(customLoadout(weapon(index))));
  assert.throws(() => inventory.saveLoadout(profile, "main_1963", "0", "edit", JSON.stringify(customLoadout(weapon(65)))), /too many saved weapon setups/u);
  assert.equal(inventory.player(profile, "main_1963").loadouts[0].loadout.primary.item, weapon(64));
  assert.equal(inventory.saveLoadout(profile, "main_1963", "0", "primary", JSON.stringify(customLoadout(weapon(1)))).loadout.primary.item, weapon(1));
  inventory.remove(profile);
  assert.equal(auth.loadoutWeapon(profile, "main_1963", 0, "primary", weapon(1)), undefined);
});

test("the custom playlist is kept per build and only takes playlist UIDs", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: [] });
  const uid = (index) => index.toString(16).toUpperCase().padStart(32, "0");
  const saved = () => inventory.player(profile, "main_1963").customPlaylists;
  assert.deepEqual(saved(), []);
  inventory.selectPlaylists(profile, "main_1963", [uid(2), uid(1)].join(","));
  assert.deepEqual(saved(), [uid(2), uid(1)]);
  for (const list of ["", "tdm", `${uid(1)},${uid(1)}`, Array.from({ length: 65 }, (_, index) => uid(index + 1)).join(",")])
    assert.throws(() => inventory.selectPlaylists(profile, "main_1963", list), /custom playlist/u);
  assert.deepEqual(saved(), [uid(2), uid(1)]);
  inventory.selectPlaylists(profile, "main_1963", "none");
  assert.deepEqual(saved(), []);
});

test("a reset empties the player's inventory, cosmetics and loadouts; deleting removes the player", (t) => {
  const { auth, profile } = fixture(t);
  const inventory = createInventory(auth, { unlocks: ["Badges"] });
  const card = released("main_1963").find((item) => item.category === "PlayerCards").item;
  inventory.grant(profile, "PlayerCards");
  inventory.equip(profile, "main_1963", "playerCard", card);
  inventory.selectPlaylists(profile, "main_1963", "0".repeat(31) + "1");
  auth.saveEntity({ profileId: profile, spaceId: ubi.SPACE_ID, type: "GeneralProfileSave", name: "GeneralProfileSave",
    tags: "[]", obj: "{}" });
  inventory.reset(profile);
  const badges = released("main_1963").filter((item) => item.category === "Badges").map((item) => item.store);
  const { challengeLocked, ...player } = inventory.player(profile, "main_1963");
  assert.deepEqual(player, { owned: badges, cosmetics: {}, loadouts: {}, customPlaylists: [], selectedLoadout: null });
  assert.ok(challengeLocked.length > 0, "every challenge reward is locked again");
  assert.equal(auth.listEntities(profile, ubi.SPACE_ID).length, 1, "a reset keeps the profile's saves");
  inventory.grant(profile, "PlayerCards");
  inventory.remove(profile);
  assert.deepEqual(auth.listAccounts(), []);
  assert.deepEqual(auth.listEntities(profile, ubi.SPACE_ID), []);
  assert.deepEqual(auth.inventory(profile), []);
  assert.throws(() => inventory.reset(profile), /no player/u);
});

test("renamed custom loadouts survive reopening the account database, separately for both builds", async (t) => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival-loadouts-"));
  let auth = createAuthService({ directory, mode: "open" });
  t.after(async () => { await auth.close(); fs.rmSync(directory, { recursive: true, force: true }); });
  auth.connect("LoadoutTester", "127.0.0.1");
  const profile = auth.listAccounts()[0].id;
  let inventory = createInventory(auth, { unlocks: [] });
  const first = customLoadout();
  first.loadout.primary.attachments = ["6ACD23B05ECD8EBA000331A497962FB7"];
  const second = { ...customLoadout(), name: "S2 setup" };
  inventory.saveLoadout(profile, "main_1963", "0", "edit", JSON.stringify(first));
  inventory.saveLoadout(profile, "s02_65", "9", "edit", JSON.stringify(second));
  for (const [build, index, entry, name] of [["main_1963", "0", first, "S3 renamed"], ["s02_65", "9", second, "S2 renamed"]]) {
    entry.name = name;
    assert.deepEqual(inventory.saveLoadout(profile, build, index, "edit", JSON.stringify(entry)), entry);
  }
  await auth.close();
  // A version-5 profile predates per-weapon setups, social tables and Discord accounts.
  const old = new DatabaseSync(path.join(directory, "accounts.sqlite"));
  old.exec(`DROP TABLE loadout_weapons; DROP TABLE friendships; DROP TABLE party_rosters; DROP TABLE discord_links;
    ALTER TABLE accounts DROP COLUMN username_changes; ALTER TABLE accounts DROP COLUMN avatar_url;
    ALTER TABLE sessions DROP COLUMN discord_access_token; PRAGMA user_version = 5;`);
  old.close();
  auth = createAuthService({ directory, mode: "open" });
  inventory = createInventory(auth, { unlocks: [] });
  assert.deepEqual(inventory.player(profile, "main_1963").loadouts, { 0: first });
  assert.deepEqual(inventory.player(profile, "s02_65").loadouts, { 9: second });
  assert.deepEqual(JSON.parse(auth.loadoutWeapon(profile, "main_1963", 0, "primary", first.loadout.primary.item)), first.loadout.primary);
  assert.deepEqual(JSON.parse(auth.loadoutWeapon(profile, "s02_65", 9, "secondary", second.loadout.secondary.item)), second.loadout.secondary);
  const switched = structuredClone(first);
  switched.loadout.primary.item = "6945663662559D1C0002BC94AE29C372";
  inventory.saveLoadout(profile, "main_1963", "0", "primary", JSON.stringify(switched));
  await auth.close();
  auth = createAuthService({ directory, mode: "open" });
  inventory = createInventory(auth, { unlocks: [] });
  assert.deepEqual(inventory.saveLoadout(profile, "main_1963", "0", "primary", JSON.stringify(first)), first,
    "inactive weapon attachments survive a restart too");
  inventory.remove(profile);
  assert.deepEqual(auth.loadouts(profile, "main_1963"), []);
  assert.deepEqual(auth.loadouts(profile, "s02_65"), []);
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
  auth.saveEntity({ profileId: profile, spaceId: ubi.SPACE_ID, type: "GeneralProfileSave", name: "GeneralProfileSave", tags: "[]", obj: '{"other_setting":42}' });
  const debug = JSON.parse((await ask("debug-profile StoreTester")).slice(3));
  assert.equal(debug.id, profile);
  assert.equal(debug.accessToken, undefined);
  const firstBoot = auth.listEntities(profile, ubi.SPACE_ID).find(row => row.type === "GeneralProfileSave");
  assert.deepEqual(JSON.parse(firstBoot.obj), { other_setting: 42, has_completed_first_boot: true });
  const admitted = auth.connect("StoreTester", "127.0.0.1");
  assert.equal(await ask(`session ${admitted.sessionId} ${profile} main_1963`), "ok {}\n");
  assert.match(await ask(`session ${admitted.sessionId} foreign main_1963`), /^error Your session has ended/u);
  auth.logout(admitted.accessToken);
  assert.match(await ask(`session ${admitted.sessionId} ${profile} main_1963`), /^error Your session has ended/u);
  await new Promise((resolve, reject) => {
    const socket = net.connect(backendConsole.server.address().port, "127.0.0.1", () =>
      socket.end(`grant ${profile} PlayerCards${" ".repeat(17000)}\n`));
    socket.on("close", resolve); socket.on("error", reject);
  });
  assert.deepEqual(auth.inventory(profile), [], "an oversized complete line cannot change ownership");
  const fromBrowser = await new Promise((resolve, reject) => {
    let received = "";
    const socket = net.connect(backendConsole.server.address().port, "127.0.0.1", () =>
      socket.end(`POST / HTTP/1.1\r\nHost: 127.0.0.1:20098\r\nContent-Type: text/plain\r\n\r\ngrant ${profile} PlayerCards\n`));
    socket.setEncoding("utf8");
    socket.on("data", (chunk) => { received += chunk; });
    socket.on("close", () => resolve(received)); socket.on("error", reject);
  });
  assert.equal(fromBrowser, "", "an HTTP request closes the console before its body runs");
  assert.deepEqual(auth.inventory(profile), []);
  assert.equal(await ask(`grant ${profile} PlayerCards`), "ok {}\n");
  const player = JSON.parse((await ask(`player ${profile} main_1963`)).slice(3));
  assert.equal(player.owned.length, released("main_1963").filter((item) => item.category === "PlayerCards").length);
  const loadout = customLoadout();
  assert.deepEqual(JSON.parse((await ask(`loadout ${profile} main_1963 2 edit ${JSON.stringify(loadout)}`)).slice(3)), loadout);
  assert.deepEqual(JSON.parse((await ask(`player ${profile} main_1963`)).slice(3)).loadouts, { 2: loadout });
  assert.match(await ask(`grant ${profile} Hats`), /^error unknown store item category Hats/u);
  assert.match(await ask("grant"), /^error grant takes 2 arguments/u);
  assert.match(await ask("drop everything"), /^error unknown command/u);
  assert.match(await ask("delete nobody"), /^error no player nobody/u);
  const complete = await ask(`match-complete ${profile} {"xpGained":100,${" ".repeat(17000)}"kills":1,"deaths":0,"assists":0,"score":0,"damage":0,`
    + `"playtimeSeconds":60,"won":false,"lost":false,"mvp":false,"factionPlaytime":{},"weaponXp":{},"statDeltas":{},`
    + `"characterXp":{},"lastMatchResult":{}}`);
  assert.match(complete, /^ok /u, "match results can exceed the ordinary command limit");
  assert.equal(JSON.parse(complete.slice(3)).xpAfter, 100);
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

test("weapon attachments can be unlocked and relocked per player", async (t) => {
  const { auth, profile } = fixture(t);
  const { ubiservicesResponse } = await import("../src/ubiservices/routes.js");
  const inventory = createInventory(auth, { unlocks: [] });
  const spaceParams = (userId) => ubiservicesResponse({
    method: "GET",
    url: new URL("https://local.invalid/v2/spaces/30101a43-422c-4c6b-ab19-e6ea319a5dfa/parameters?parameterGroups=battlecat-baseFeatureSwitches"),
    headers: { "ubi-appbuildid": "main_1963" },
    body: Buffer.alloc(0),
    identity: { userId },
  }, auth).body.parameters["battlecat-baseFeatureSwitches"].fields;

  assert.equal(inventory.players().find((p) => p.id === profile).attachmentsUnlocked, false);
  assert.equal(spaceParams(profile).attachmentLock, true);

  inventory.setAttachmentsUnlocked(profile, true);
  assert.equal(inventory.players().find((p) => p.id === profile).attachmentsUnlocked, true);
  assert.equal(spaceParams(profile).attachmentLock, false);

  // Other players remain unaffected.
  auth.connect("OtherPlayer", "127.0.0.1");
  const other = auth.listAccounts().find((a) => a.username === "OtherPlayer").id;
  assert.equal(spaceParams(other).attachmentLock, true);

  inventory.setAttachmentsUnlocked(profile, false);
  assert.equal(inventory.players().find((p) => p.id === profile).attachmentsUnlocked, false);
  assert.equal(spaceParams(profile).attachmentLock, true);

  // Reset clears the per-player attachment unlock too.
  inventory.setAttachmentsUnlocked(profile, true);
  inventory.reset(profile);
  assert.equal(inventory.players().find((p) => p.id === profile).attachmentsUnlocked, false);
});
