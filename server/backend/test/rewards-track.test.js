import assert from "node:assert/strict";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createAuthService } from "../src/auth/service.js";
import { createConsole } from "../src/console.js";
import { createInventory } from "../src/inventory.js";
import { createProgression } from "../src/progression.js";
import { createRewardsTrack, parseTracks, shownXp, tierAt } from "../src/rewards-track.js";
import storeItems from "../src/store-items.cjs";
import { createBattlePassService } from "../src/ubiservices/battlepass.js";
import { createStoreService } from "../src/ubiservices/store.js";
import ubi from "../src/ubi.cjs";

const BUILD = "main_1963";
const items = storeItems.STORE_ITEMS[BUILD];
const usable = (category) => items.filter((item) => item.category === category && !item.default && !item.unreleased);
const BOOSTER = "41923D23FF2FF84EF001EC208D607E8D";
const logger = { info() {}, warn() {} };
const [card, outfit, skin, pose, emoji] = ["PlayerCards", "Outfits", "WeaponSkins", "Poses", "EmojiPacks"].map((category) => usable(category)[0].store);
const tier = (item, more = {}) => ({ rewards: [{ item, ...more }] });
const track = (id, tiers, more = {}) => ({ id, name: id.toUpperCase(), xpPerTier: 100, tiers, ...more });

function fixture(t, data, options = {}) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival-track-"));
  const auth = createAuthService({ directory, mode: "open" });
  t.after(async () => { await auth.close(); fs.rmSync(directory, { recursive: true, force: true }); });
  auth.connect("TrackTester", "127.0.0.1");
  const write = (value) => fs.writeFileSync(path.join(directory, "rewards-track.json"), typeof value === "string" ? value : JSON.stringify(value));
  if (data) write(data);
  const config = { authDataDirectory: directory, unlocks: [] };
  const rewards = createRewardsTrack({ auth, config, logger, ...options });
  return { auth, config, rewards, directory, write, profile: auth.listAccounts()[0].id };
}
const stock = (auth, profile) => Object.fromEntries(auth.inventory(profile).map(({ store_uid, quantity }) => [store_uid, quantity]));

test("the shipped track is valid and gives each cosmetic once", () => {
  const data = JSON.parse(fs.readFileSync(new URL("../config/rewards-track.json", import.meta.url), "utf8"));
  const { enabled, tracks } = parseTracks(data, { items });
  assert.ok(enabled && tracks.length > 1);
  const stores = tracks.flatMap((entry) => entry.tiers.flatMap(({ rewards }) => rewards.map(({ item }) => item.store)));
  assert.equal(new Set(stores).size, stores.length);
});

test("every item type can be a reward and has an image the server holds", async (t) => {
  const categories = storeItems.CATEGORIES.filter((category) => category !== "Rewards" && usable(category).length);
  assert.ok(["Badges", "Boosters", "Characters", "EmojiPacks", "Emojis", "Outfits", "PlayerCards", "Poses", "Reticles", "WeaponSkins", "Weapons"]
    .every((category) => categories.includes(category)), categories.join());
  const picks = categories.map((category) => usable(category)[0]);
  const { rewards, auth, profile } = fixture(t, { tracks: [track("all", picks.map((item) => tier(item.store)))] });
  const service = createBattlePassService(rewards);
  const identity = { userId: profile, appBuildId: BUILD };
  const { seasons: [season] } = service("GET", new URL(`https://x/v2/spaces/${ubi.SPACE_ID}/battlepasses/seasons`), identity).body;
  for (const [index, item] of picks.entries()) {
    const [reward] = season.tiers[index].freeRewards;
    assert.equal(reward.itemId, storeItems.storeItemId(item.store));
    assert.ok(reward.displayName, item.category);
    // The client draws player cards and poses with its own art.
    if (["PlayerCards", "Poses"].includes(item.category)) { assert.equal(reward.thumbnailImage, ""); continue; }
    assert.match(reward.thumbnailImage, /^https:\/\/public-ubiservices\.ubi\.com\/revival\/items\/[0-9a-f]{8}\/[a-z0-9_-]+\.png$/u, item.category);
    const image = service("GET", new URL(reward.thumbnailImage));
    assert.equal(image.status, 200);
    assert.equal(image.body.subarray(1, 4).toString(), "PNG");
  }
  rewards.grantXp(profile, picks.length * 100);
  const owned = new Set(createInventory(auth, {}).owned(profile, BUILD));
  assert.ok(picks.every((item) => owned.has(item)));
  assert.equal(service("GET", new URL("https://x/revival/items/00000000/missing.png")).status, 404);
  assert.equal(service("GET", new URL("https://x/revival/items/00000000/..%2f..%2fnews.png")), null);
});

test("chapters follow each other, carry XP over and give rewards once", (t) => {
  const { auth, rewards, profile, write } = fixture(t, { tracks: [track("one", [tier(card), tier(outfit)]), track("two", [tier(skin, { quantity: 1 }), tier(BOOSTER, { quantity: 2 })])] });
  assert.deepEqual(rewards.grantXp(profile, 150).unlocked, [card]);
  assert.equal(rewards.current(profile, BUILD).track.id, "one");
  const result = rewards.grantXp(profile, 170);
  assert.deepEqual(result.tiers, [{ track: "one", from: 1, to: 2 }, { track: "two", from: 0, to: 1 }]);
  assert.equal(rewards.current(profile, BUILD).track.id, "two");
  assert.deepEqual({ ...rewards.current(profile, BUILD), track: 0, art: 0 }, { track: 0, art: 0, xp: 120, reached: 1, rest: 20 });
  // More than the track needs is dropped, and the finished track stays on the screen.
  assert.equal(rewards.grantXp(profile, 1000).xpGained, 80);
  assert.equal(rewards.current(profile, BUILD).reached, 2);
  assert.equal(stock(auth, profile)[BOOSTER], 2);
  assert.deepEqual(rewards.grantXp(profile, 1000).unlocked, []);
  // A host's revoke lasts; a reward added to a tier reached before is given at the next join.
  auth.revokeItems(profile, [card]);
  write({ tracks: [track("one", [tier(card), { rewards: [{ item: outfit }, { item: pose }] }]), track("two", [tier(skin), tier(BOOSTER, { quantity: 3 })])] });
  rewards.player(profile, BUILD);
  const after = stock(auth, profile);
  assert.deepEqual([after[card], after[pose], after[BOOSTER]], [undefined, 1, 3]);
});

test("a timed track comes first in its window and the chapters continue after it", (t) => {
  let time = Date.parse("2027-01-01T00:00:00Z");
  const { rewards, profile } = fixture(t, { tracks: [track("chapter", [tier(card), tier(outfit)]),
    track("winter", [tier(skin), tier(pose)], { startsAt: "2027-01-10T00:00:00Z", endsAt: "2027-01-20T00:00:00Z" })] }, { now: () => time });
  rewards.grantXp(profile, 120);
  assert.equal(rewards.current(profile, BUILD).track.id, "chapter");
  time = Date.parse("2027-01-12T00:00:00Z");
  assert.equal(rewards.current(profile, BUILD).track.id, "winter");
  rewards.grantXp(profile, 130);
  time = Date.parse("2027-01-21T00:00:00Z");
  assert.deepEqual([rewards.current(profile, BUILD).track.id, rewards.current(profile, BUILD).xp], ["chapter", 120]);
  assert.equal(rewards.status(profile).tracks[1].xp, 130, "the unfinished event keeps its progress");
});

test("tiers with their own cost reach the client as percents of a tier", (t) => {
  const { rewards, profile } = fixture(t, { tracks: [track("mixed", [tier(card), { xp: 400, ...tier(outfit) }, tier(skin)])] });
  rewards.grantXp(profile, 300);
  const { track: mixed, xp } = rewards.current(profile, BUILD);
  assert.deepEqual(tierAt(mixed, xp), { reached: 1, rest: 200 });
  assert.equal(mixed.interval, 100);
  assert.equal(shownXp(mixed, xp), 150);
  assert.equal(shownXp(mixed, mixed.total), 300);
  const service = createBattlePassService(rewards);
  const identity = { userId: profile, appBuildId: BUILD };
  const { seasons: [season] } = service("GET", new URL("https://x/v2/spaces/s/battlepasses/seasons?tierDetails=true"), identity).body;
  const { progressions: [progress] } = service("GET", new URL(`https://x/v2/profiles/${profile}/battlepasses/seasons`), identity).body;
  assert.equal(season.tiersInterval, 100);
  assert.deepEqual([progress.seasonId, progress.progression, progress.lastTierReached, progress.tierProgression], [season.id, 150, 1, 50]);
  assert.ok(!Array.isArray(progress.bankableTiers));
  // The client reads the XP as the quantity of the track's own item.
  const inventory = createStoreService({}, createInventory(auth(t, rewards), {}), rewards)("GET", new URL(`https://x/v1/profiles/${profile}/inventory`), identity);
  assert.equal(inventory.body.items.find(({ itemId }) => itemId === season.progressionItemId).quantity, 150);
  function auth() { return { findAccount: (id) => ({ id }), inventory: () => [], spentBoosterStock: () => [] }; }
});

test("XP comes from matches, wins and daily challenges at the configured rates", (t) => {
  const { rewards, profile } = fixture(t, { xp: { playerXp: 0.5, dailyChallenges: 2, perMatch: 10, perWin: 5 }, tracks: [track("one", Array.from({ length: 20 }, () => ({ rewards: [] })))] });
  rewards.earn(profile, { playerXp: 100, dailyXp: 30, matches: 1, wins: 1 });
  assert.equal(rewards.current(profile, BUILD).xp, 50 + 60 + 10 + 5);
});

test("a finished match advances the track and resets keep or take back its rewards", (t) => {
  const { auth, rewards, profile } = fixture(t, { tracks: [track("one", [tier(card), tier(usable("Weapons")[0].store)], { xpPerTier: 1000 })] });
  const progression = createProgression(auth, null, null, rewards);
  const match = { xpGained: 2500, won: true, lost: false, mvp: false, kills: 1, deaths: 1, assists: 0, score: 100, damage: 100, playtimeSeconds: 300,
    statDeltas: {}, characterXp: {}, factionPlaytime: {}, weaponXp: {}, lastMatchResult: {} };
  const delta = progression.recordMatch(profile, JSON.stringify(match));
  assert.deepEqual(delta.rewardsTrack, { xpGained: 2000, tiers: [{ track: "one", from: 0, to: 2 }] });
  assert.ok(delta.newlyUnlocked.includes(card));
  // Relocking unearned challenge rewards leaves a weapon the track gave.
  progression.relockChallenges(profile);
  assert.equal(stock(auth, profile)[usable("Weapons")[0].store], 1);
  progression.reset(profile, "rewards");
  assert.deepEqual([stock(auth, profile)[card], rewards.current(profile, BUILD).xp], [undefined, 0]);
  rewards.grantXp(profile, 1000);
  assert.equal(stock(auth, profile)[card], 1);
  progression.reset(profile, "all");
  assert.deepEqual([stock(auth, profile)[card], rewards.current(profile, BUILD).xp], [undefined, 0]);
});

test("problems in the file are named and the last valid track stays in force", (t) => {
  const { rewards, profile, write } = fixture(t, { tracks: [track("one", [tier(card)])] });
  assert.equal(rewards.current(profile, BUILD).track.id, "one");
  write({ tracks: [track("One", [tier("nothing"), tier(card), tier(card)], { xpPerTier: 0, color: "red" })] });
  assert.equal(rewards.current(profile, BUILD).track.id, "one");
  const { error } = rewards.describe();
  for (const part of ["tracks[0].id", 'unknown item "nothing"', "already in tier 2", "xpPerTier", 'unknown setting "color"']) assert.ok(error.includes(part), `${part} in ${error}`);
  write({ enabled: false, tracks: [] });
  assert.equal(rewards.player(profile, BUILD), null);
  assert.equal(rewards.describe().error, null);
  assert.equal(rewards.player(profile, "s02_65"), null, "Season 2 has no rewards track");
});

test("items are found by file name, and unusable ones are refused", () => {
  const name = usable("PlayerCards")[0].path.split("/").at(-1).split(".")[0];
  assert.equal(parseTracks({ tracks: [track("a", [tier(name)])] }, { items }).tracks[0].tiers[0].rewards[0].item.store, card);
  for (const [item, message] of [[items.find((entry) => entry.category === "Rewards").store, /no item players can own/u],
    [items.find((entry) => entry.unreleased && !entry.default).store, /never released/u], [items.find((entry) => entry.default && !entry.unreleased).store, /already has/u]])
    assert.throws(() => parseTracks({ tracks: [track("a", [tier(item)])] }, { items }), message);
});

test("the console edits the track and reports a player's progress to the game server", async (t) => {
  const { auth, config, profile, directory } = fixture(t, null);
  const { server } = createConsole({ address: "127.0.0.1:1", auth, config, logger });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  const ask = (line) => new Promise((resolve, reject) => {
    const socket = net.connect(server.address().port, "127.0.0.1", () => socket.write(`${line}\n`));
    let text = "";
    socket.setEncoding("utf8").on("error", reject).on("data", (chunk) => {
      text += chunk;
      if (!text.endsWith("\n")) return;
      socket.destroy();
      const [, status, answer] = /^(\S+) (.*)\n$/su.exec(text);
      status === "ok" ? resolve(JSON.parse(answer)) : reject(new Error(answer));
    });
  });
  const shipped = await ask("rewards-track");
  assert.deepEqual([shipped.custom, shipped.error], [false, null]);
  // The whole shipped track fits through the console.
  assert.equal((await ask(`rewards-track-save ${JSON.stringify(shipped.config)}`)).custom, true);
  await assert.rejects(ask('rewards-track-save {"tracks":[{"id":"x"}]}'), /tiers list/u);
  await ask(`rewards-track-save ${JSON.stringify({ tracks: [track("mine", [tier(card), tier(emoji)])] })}`);
  assert.ok(fs.existsSync(path.join(directory, "rewards-track.json")));
  assert.equal((await ask(`grant-rewards-xp ${profile} 130`)).status.tracks[0].tier, 1);
  const player = await ask(`player ${profile} ${BUILD}`);
  assert.ok(player.owned.includes(card));
  assert.deepEqual(Object.values(player.rewardsTrack.progress), [130]);
  assert.match(Object.keys(player.rewardsTrack.progress)[0], /^B47C0000[0-9A-F]{24}$/u);
  assert.ok((await ask("rewards-items")).some((item) => item.item === card));
  assert.equal((await ask("rewards-track-default")).custom, false);
});
