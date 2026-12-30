import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { openAccountStore } from "../src/auth/store.js";
import { loadCustomQuests, parseCustomQuests } from "../src/custom-quests.js";
import { createInventory } from "../src/inventory.js";
import { createProgression, playerLevelFromXp, weaponLevelFromXp, prestigeLevelFromXp, prestigeXpForLevel, isTrackableWeapon, computeSkillRating, dailyPeriod, drawDailies } from "../src/progression.js";

/// A complete match-complete payload as the game server sends it, with `fields` replaced.
const match = (fields) => JSON.stringify({
  xpGained: 0, kills: 0, deaths: 0, assists: 0, headshots: 0, score: 0, damage: 0, healing: 0, captures: 0, bestStreak: 0,
  playtimeSeconds: 0, won: false, lost: false, mvp: false, factionPlaytime: {}, weaponXp: {}, statDeltas: {}, characterXp: {},
  lastMatchResult: {}, ...fields,
});


test("player and weapon XP curves match game assets", () => {
  // BattleCatXP: 4000 + 1000 * level per level (5000 for lv1->2, 6000 for lv2->3)
  assert.equal(playerLevelFromXp(0), 1);
  assert.equal(playerLevelFromXp(4999), 1);
  assert.equal(playerLevelFromXp(5000), 2);
  assert.equal(playerLevelFromXp(11000), 3);

  assert.equal(weaponLevelFromXp(0), 1);
  assert.equal(weaponLevelFromXp(1499), 1);
  assert.equal(weaponLevelFromXp(1500), 2);
  assert.equal(weaponLevelFromXp(1500 * 99), 100);
});

test("XDSkillRating matches skill_rating_dictionary.mdict formula", () => {
  // Exact average player across all 4 metrics -> 100
  assert.equal(computeSkillRating({ spm: 350, kdr: 0.75, mmr: 12.5, dpm: 250 }), 100);
  // Clamped maximum -> (1.2 + 1.5 + 0.8 + 0.3) * 100 = 380
  assert.equal(computeSkillRating({ spm: 5000, kdr: 10, mmr: 100, dpm: 5000 }), 380);
  // Zero -> 0
  assert.equal(computeSkillRating({ spm: 0, kdr: 0, mmr: 0, dpm: 0 }), 0);
});

test("recordMatch persists XP, weapon mastery skin unlocks, skill rating, badges and last match result", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bc-prog-"));
  const store = openAccountStore(dir);
  try {
    const now = Math.floor(Date.now() / 1000);
    const user = store.openProfile("ProgTester", now);
    const auth = {
      findAccount: (id) => store.findById(id),
      grantItems: (id, stores) => store.grantItems(id, stores),
      inventory: (id) => store.inventory(id),
      progression: (id) => store.progression(id),
      saveProgression: (id, row) => store.saveProgression(id, row),
      weaponProgressions: (id) => store.weaponProgressions(id),
      saveWeaponProgressions: (id, entries) => store.saveWeaponProgressions(id, entries),
      playerStats: (id) => store.playerStats(id),
      savePlayerStats: (id, entries) => store.savePlayerStats(id, entries),
      lastMatchResult: (id) => store.lastMatchResult(id),
      saveLastMatchResult: (id, json) => store.saveLastMatchResult(id, json, now),
      deleteWeaponProgression: (id, uid) => store.deleteWeaponProgression(id, uid),
      deletePlayerStats: (id) => store.deletePlayerStats(id),
      deleteLastMatchResult: (id) => store.deleteLastMatchResult(id),
      deleteProgression: (id) => store.deleteProgression(id),
      revokeItems: (id, stores) => store.revokeItems(id, stores),
      challengeState: (id) => store.challengeState(id),
      saveChallengeState: (id, state) => store.saveChallengeState(id, state),
      prestigeState: (id) => store.prestigeState(id),
      savePrestigeState: (id, state) => store.savePrestigeState(id, state),
    };
    const prog = createProgression(auth);
    const acr = "6ACD23B05EDFC45A000330FD32B42D10";

    const result = prog.recordMatch(user.id, match({
      xpGained: 6500,
      kills: 15,
      deaths: 5,
      assists: 4,
      headshots: 4,
      score: 2500,
      damage: 1800,
      healing: 0,
      captures: 2,
      bestStreak: 6,
      playtimeSeconds: 300,
      won: true,
      lost: false,
      mvp: true,
      factionPlaytime: { "0": 300 },
      weaponXp: { [acr]: 1500 * 100 }, // Reaches level 101 -> Bronze mastery skin unlock!
      lastMatchResult: { mapKey: "arena", modeKey: "tdm", scores: [100, 60], winners: [0], localTeam: 0, rows: [] },
    }));

    assert.equal(result.levelBefore, 1);
    assert.equal(result.levelAfter, 2);
    assert.equal(result.xpAfter, 6500);
    assert.ok(result.matchSkillRating > 100);
    assert.ok(result.newlyUnlocked.length >= 1, "should unlock Bronze mastery skin + badges");
    assert.ok(result.newlyUnlocked.includes("0932610664625CB40000DCDB8890AE65"), "level 50 also unlocks the authored Pristine skin");

    const loaded = prog.get(user.id);
    assert.equal(loaded.level, 2);
    assert.equal(loaded.weapons[acr].level, 101);
    assert.equal(loaded.statHistory.length, 1);
    assert.equal(loaded.statHistory[0].kdr, 300);

    // A match left early adds its totals, and the career page's newest entry follows the career averages.
    prog.recordLeave(user.id, JSON.stringify({ kills: 1, deaths: 3, assists: 0, score: 100, damage: 90, playtimeSeconds: 60,
      factionPlaytime: { "0": 20, "15": 40 } }));
    const left = prog.get(user.id);
    assert.deepEqual([left.matchesPlayed, left.playtimeSeconds, left.kills, left.deaths], [1, 360, 16, 8]);
    assert.deepEqual(left.factionPlaytime, { "0": 320, "15": 40 });
    assert.deepEqual([left.statHistory.length, left.statHistory[0].kdr], [1, 200]);
    assert.equal(loaded.lastMatchResult.mapKey, "arena");
    assert.ok(store.inventory(user.id).length >= 1);

    // Challenge statistics of a match left early count too, and finish an unlock.
    const cherryBomb = "EB2E170E669093240002C40223287DE7";
    const cherryReward = "B3284115670431A60002C3BBBF31D705";
    const leave = (statDeltas) => prog.recordLeave(user.id, JSON.stringify({ kills: 0, deaths: 0, assists: 0, score: 0, damage: 0,
      playtimeSeconds: 0, factionPlaytime: {}, statDeltas }));
    leave({ [cherryBomb]: 49 });
    assert.equal(prog.get(user.id).stats[cherryBomb], 49);
    assert.ok(!store.inventory(user.id).some((entry) => entry.store_uid === cherryReward));
    leave({ [cherryBomb]: 1 });
    assert.ok(store.inventory(user.id).some((entry) => entry.store_uid === cherryReward));
    assert.equal(prog.get(user.id).matchesPlayed, 1, "the match itself does not count");

    // Character mastery XP unlocks Bronze outfit at level 100 (150,000 XP, 1500 * L)
    const cleaner = "75CD3A246160DE670002FE2E1349B63B";
    const beforeBronze = prog.grantCharacterXp(user.id, cleaner, 1500 * 100 - 1);
    assert.deepEqual(beforeBronze.unlocked, []);
    const atBronze = prog.grantCharacterXp(user.id, cleaner, 1);
    assert.equal(atBronze.unlocked.length, 1);
    assert.ok(store.inventory(user.id).some((entry) => entry.store_uid === atBronze.unlocked[0]));

    // Badge statDeltas unlock tier 1 badge when crossing threshold (Big Head: 10 headshots)
    const bigHeadStat = "7CDDB1A866FEF0560002C4CB44242739";
    const badgeResult = prog.recordMatch(user.id, match({
      xpGained: 500,
      kills: 10,
      deaths: 2,
      headshots: 10,
      playtimeSeconds: 120,
      statDeltas: { [bigHeadStat]: 10 },
    }));
    assert.ok(badgeResult.newlyUnlocked.includes("072799216712B2CB0002C40F4192CB75"));
    assert.equal(badgeResult.progression.stats[bigHeadStat], 10);

    // Individual & full resets
    const m4a1 = "6ACD23B05EDFC6A500033109DC46488C";
    prog.grantWeaponXp(user.id, m4a1, 3000);
    assert.equal(prog.get(user.id).weapons[m4a1].level, 3);

    let after = prog.reset(user.id, `weapons:${acr}`);
    assert.equal(after.weapons[acr], undefined);
    assert.equal(after.weapons[m4a1].level, 3);
    assert.equal(after.level, 2);

    after = prog.reset(user.id, "player");
    assert.equal(after.level, 1);
    assert.equal(after.xp, 0);
    assert.equal(after.weapons[m4a1].level, 3);
    assert.equal(after.statHistory.length, 2);

    after = prog.reset(user.id, "badges");
    assert.deepEqual(after.stats, {});
    assert.equal(after.weapons[m4a1].level, 3);

    after = prog.reset(user.id, "all");
    assert.equal(after.level, 1);
    assert.deepEqual(after.weapons, {});
    assert.deepEqual(after.stats, {});
    assert.equal(after.statHistory.length, 0);
    assert.equal(after.lastMatchResult, null);

    // A statistic that keeps the best match only rises above the earlier best, also when the player left early.
    const fineAttire = JSON.parse(fs.readFileSync(new URL("../../../data/content/progression.json", import.meta.url), "utf8")).badges
      .filter((badge) => badge.name === "Fine Attire");
    const [{ statUid: attire }] = fineAttire;
    const bestOf = (value) => prog.recordMatch(user.id, match({ statBests: { [attire]: value } })).newlyUnlocked;
    assert.deepEqual(bestOf(3), [fineAttire[0].rewardStoreUid]);
    assert.deepEqual(bestOf(3), []);
    prog.recordLeave(user.id, JSON.stringify({ kills: 0, deaths: 0, assists: 0, score: 0, damage: 0,
      playtimeSeconds: 0, factionPlaytime: {}, statDeltas: {}, statBests: { [attire]: 5 } }));
    assert.equal(prog.get(user.id).stats[attire], 5);
    assert.deepEqual(bestOf(6), [fineAttire[2].rewardStoreUid]);
  } finally {
    store.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("Pyroclastic requires level 500 and the authored level 400 weapon class counts", () => {
  const { weaponMastery: { challengeGroups } } = JSON.parse(fs.readFileSync(
    new URL("../../../data/content/progression.json", import.meta.url), "utf8"));
  const { weapons } = JSON.parse(fs.readFileSync(
    new URL("../../../data/content/weapons/ammo.json", import.meta.url), "utf8"));
  const acr = "6ACD23B05EDFC45A000330FD32B42D10";
  const pyroclastic = "B335510964C8DDFD0002BFB1050C1625";
  const progressions = new Map();
  const inventory = new Set();
  const auth = {
    findAccount: (id) => ({ id }),
    weaponProgressions: () => [...progressions.values()],
    saveWeaponProgressions: (_, entries) => {
      for (const entry of entries) progressions.set(entry.weapon_uid, entry);
    },
    inventory: () => [...inventory].map((store_uid) => ({ store_uid })),
    grantItems: (_, items) => items.forEach((uid) => inventory.add(uid)),
  };
  const prog = createProgression(auth);
  const to400 = 1500 * 399;
  assert.ok(!prog.grantWeaponXp("player", acr, 1500 * 499).unlocked.includes(pyroclastic));
  const qualifyingWeapons = Object.entries(challengeGroups.requirements).flatMap(([group, threshold]) =>
    Object.keys(challengeGroups.weapons)
      .filter((uid) => uid !== acr && weapons[uid].weaponGroup === group)
      .slice(0, threshold - Number(weapons[acr].weaponGroup === group))
  );
  const last = qualifyingWeapons.pop();
  for (const weapon of qualifyingWeapons) prog.grantWeaponXp("player", weapon, to400);
  assert.ok(!inventory.has(pyroclastic));
  assert.ok(prog.grantWeaponXp("player", last, to400).unlocked.includes(pyroclastic));
  assert.ok(inventory.has(pyroclastic));
  assert.ok(!prog.grantWeaponXp("player", last, 1).unlocked.includes(pyroclastic));
});

test("daily periods start at 09:00 UTC and draw one challenge per difficulty", () => {
  assert.equal(dailyPeriod(Date.UTC(2026, 0, 2, 8, 59)), dailyPeriod(Date.UTC(2026, 0, 1, 9)));
  assert.equal(dailyPeriod(Date.UTC(2026, 0, 2, 9)), dailyPeriod(Date.UTC(2026, 0, 1, 9)) + 1);
  const drawn = drawDailies(() => 0);
  assert.deepEqual(drawn.map(({ difficulty }) => difficulty), ["easy", "medium", "hard"]);
  assert.equal(new Set(drawn.map(({ challengeUid }) => challengeUid)).size, 3);
  assert.ok(drawn.every(({ threshold }) => threshold > 0));
});

test("daily challenges grant XP; legacy groups unlock by statistic or opted-in XP", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bc-chal-"));
  const store = openAccountStore(dir);
  try {
    const user = store.openProfile("ChallengeTester", Math.floor(Date.now() / 1000));
    const auth = Object.create(store, {
      findAccount: { value: (id) => store.findById(id) },
      saveLastMatchResult: { value: (id, json) => store.saveLastMatchResult(id, json, 0) },
    });
    const prog = createProgression(auth);
    const [easy] = prog.get(user.id).dailyChallenges;
    const stat = JSON.parse(store.challengeState(user.id)).daily.challenges[0].statUid;
    const daily = prog.recordMatch(user.id, match({ xpGained: 100, statDeltas: { [stat]: easy.threshold } }));
    assert.equal(daily.dailyXp, 5000);
    assert.equal(daily.xpAfter, 5100);
    assert.ok(daily.progression.dailyChallenges[0].completed);
    assert.equal(prog.recordMatch(user.id, match({ statDeltas: { [stat]: easy.threshold } })).dailyXp, 0);

    const statGroup = JSON.parse(fs.readFileSync(new URL("../../../data/content/progression.json", import.meta.url)))
      .legacyChallenges.find(({ optIn, rewardStoreUids }) => !optIn && rewardStoreUids.length);
    const unlocked = prog.recordMatch(user.id, match({ statDeltas: { [statGroup.statUid]: statGroup.threshold } }));
    assert.ok(statGroup.rewardStoreUids.every((uid) => unlocked.newlyUnlocked.includes(uid)));

    const xpGroup = JSON.parse(fs.readFileSync(new URL("../../../data/content/progression.json", import.meta.url)))
      .legacyChallenges.find(({ optIn, rewardStoreUids }) => optIn && rewardStoreUids.length);
    assert.throws(() => prog.legacyOptIn(user.id, statGroup.groupUid));
    assert.equal(prog.grantXp(user.id, String(xpGroup.threshold)).unlocked.length, 0, "XP before opting in does not count");
    assert.equal(prog.legacyOptIn(user.id, xpGroup.groupUid).legacyOptedIn, xpGroup.groupUid);
    assert.deepEqual(prog.grantXp(user.id, String(xpGroup.threshold)).unlocked, xpGroup.rewardStoreUids);
    const done = prog.get(user.id);
    assert.equal(done.legacyOptedIn, null);
    assert.equal(done.legacyProgress[xpGroup.groupUid], xpGroup.threshold);

    // Relocking keeps earned rewards; a challenge reset locks them all again.
    const owns = (uid) => store.inventory(user.id).some(({ store_uid }) => store_uid === uid);
    const locked = prog.relockChallenges(user.id).revoked;
    assert.ok(!locked.includes(xpGroup.rewardStoreUids[0]) && !locked.includes(statGroup.rewardStoreUids[0]));
    assert.ok(owns(xpGroup.rewardStoreUids[0]) && owns(statGroup.rewardStoreUids[0]));
    prog.reset(user.id, "challenges");
    assert.ok(!owns(xpGroup.rewardStoreUids[0]) && owns(statGroup.rewardStoreUids[0]), "lifetime statistics still earn theirs");
    prog.reset(user.id, "all");
    assert.ok(!owns(statGroup.rewardStoreUids[0]));
  } finally {
    store.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("custom quests count from zero, not from lifetime statistics, and give their reward once", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bc-quest-"));
  const store = openAccountStore(dir);
  try {
    const user = store.openProfile("QuestTester", Math.floor(Date.now() / 1000));
    const prog = createProgression(Object.create(store, {
      findAccount: { value: (id) => store.findById(id) },
      saveLastMatchResult: { value: (id, json) => store.saveLastMatchResult(id, json, 0) },
    }));
    const quests = loadCustomQuests();
    const quest = quests.find(({ threshold }) => threshold >= 20);
    const { groupUid, statUid, threshold, rewardStoreUids: [reward] } = quest;
    const owns = () => store.inventory(user.id).some(({ store_uid }) => store_uid === reward);
    const progress = () => prog.get(user.id).legacyProgress[groupUid] ?? 0;

    store.savePlayerStats(user.id, [[statUid, threshold * 10]]);
    assert.equal(progress(), 0, "what the player did before does not count");
    prog.recordMatch(user.id, match({}));
    assert.deepEqual([progress(), owns()], [0, false]);
    prog.recordMatch(user.id, match({ statDeltas: { [statUid]: 5 } }));
    prog.recordLeave(user.id, JSON.stringify({ kills: 0, deaths: 0, assists: 0, score: 0, damage: 0, playtimeSeconds: 0, statDeltas: { [statUid]: 3 } }));
    assert.deepEqual([progress(), owns()], [8, false]);
    const others = quests.filter((other) => other.statUid !== statUid).map((other) => prog.get(user.id).legacyProgress[other.groupUid] ?? 0);
    assert.ok(others.every((value) => value === 0), "only quests of that statistic advance");

    const done = prog.recordMatch(user.id, match({ statDeltas: { [statUid]: threshold } }));
    assert.ok(done.newlyUnlocked.includes(reward));
    assert.deepEqual([progress(), owns()], [threshold, true]);
    assert.ok(!prog.recordMatch(user.id, match({ statDeltas: { [statUid]: 5 } })).newlyUnlocked.includes(reward), "given once");
    assert.ok(!prog.relockChallenges(user.id).revoked.includes(reward));

    prog.reset(user.id, "challenges");
    assert.deepEqual([progress(), owns()], [0, false]);
    // A host lowered the threshold below this progress: the next match gives the reward.
    store.saveChallengeState(user.id, JSON.stringify({ legacy: { progress: { [groupUid]: threshold + 5 } } }));
    assert.ok(prog.recordMatch(user.id, match({})).newlyUnlocked.includes(reward));
  } finally {
    store.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("custom quest mistakes are named", () => {
  const skin = { title: "Sugar Rush", kind: "WeaponSkinItem", uid: "A".repeat(32), storeUid: "B".repeat(32), path: "a/b.mitem", picture: "a/b.dds" };
  const skins = { sugar: skin };
  const quest = { id: 1, goal: "Win 5 matches", statUid: "C".repeat(32), threshold: 5, skin: "sugar" };
  const parse = (change) => parseCustomQuests({ enabled: true, quests: [{ ...quest, ...change }] }, skins);
  assert.deepEqual(parse({}).map(({ groupUid, challengeUid, rewardStoreUids }) => [groupUid, challengeUid, rewardStoreUids]),
    [["B47C7E57C0DE00030002C50001000009", "B47C7E57C0DE00030002C50001000007", ["B".repeat(32)]]]);
  assert.deepEqual(parseCustomQuests({ enabled: false, quests: [quest] }, skins), []);
  for (const [change, problem] of [[{ id: 0 }, /id must/u], [{ threshold: 0 }, /threshold/u], [{ statUid: "x" }, /statUid/u], [{ skin: "toString" }, /skins\.json/u],
    [{ goal: 'Say "hi"' }, /goal/u], [{ goal: "two\nlines" }, /goal/u]]) assert.throws(() => parse(change), problem);
  assert.throws(() => parseCustomQuests({ enabled: true, quests: [quest, quest] }, skins), /custom quest 2 .*already used/u);
  const own = new Set(JSON.parse(fs.readFileSync(new URL("../../../data/content/progression.json", import.meta.url), "utf8")).legacyChallenges.map(({ groupUid }) => groupUid));
  assert.ok(loadCustomQuests().every(({ groupUid }) => !own.has(groupUid)), "the game's own challenges stay");
});

test("prestige tracks, locking, token unlocks, loadout enforcement and non-weapon filtering", () => {
  // Prestige XP curve from xpsystem.rejuice: Track 1 = 29 * 14500 = 420500 -> level 30
  assert.equal(prestigeLevelFromXp(0), 1);
  assert.equal(prestigeLevelFromXp(14499), 1);
  assert.equal(prestigeLevelFromXp(14500), 2);
  assert.equal(prestigeXpForLevel(30), 29 * 14500);
  assert.equal(prestigeLevelFromXp(29 * 14500), 30);
  assert.equal(prestigeLevelFromXp(29 * 14500 + 23000), 31);
  assert.equal(prestigeLevelFromXp(999_999_999), 291);

  // Only real firearms track weapon XP/levels; gadgets and abilities (e.g. Highwaymen turret) do not.
  const acr = "6ACD23B05EDFC45A000330FD32B42D10";
  const m4a1 = "6ACD23B05EDFC6A500033109DC46488C";
  const m9 = "694566366196C7620002DF68CCF14EE3";
  const frag = "5C421F5C5FCDF4600002D876115C6466";
  const turret = "657B1595593EA9AC000034C46FE37752";
  assert.equal(isTrackableWeapon(acr), true);
  assert.equal(isTrackableWeapon(frag), false);
  assert.equal(isTrackableWeapon(turret), false);

  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bc-prestige-"));
  const store = openAccountStore(dir);
  try {
    const now = Math.floor(Date.now() / 1000);
    const user = store.openProfile("PrestigeTester", now);
    const auth = {
      findAccount: (id) => store.findById(id),
      listAccounts: () => store.listAccounts(),
      grantItems: (id, stores) => store.grantItems(id, stores),
      revokeItems: (id, stores) => store.revokeItems(id, stores),
      inventory: (id) => store.inventory(id),
      spentBoosterStock: (id) => store.spentBoosterStock(id),
      boosters: (id) => store.boosters(id),
      cosmetics: (id, build) => store.cosmetics(id, build),
      equip: (id, build, slot, item) => store.equip(id, build, slot, item),
      loadouts: (id, build) => store.loadouts(id, build),
      loadoutWeapon: (id, build, slot, role, item) => store.loadoutWeapon(id, build, slot, role, item),
      saveLoadout: (id, build, slot, json) => store.saveLoadout(id, build, slot, json),
      selectedLoadout: (id, build) => store.selectedLoadout(id, build),
      customPlaylists: (id, build) => store.customPlaylists(id, build),
      selectLoadout: (id, build, kind, value) => store.selectLoadout(id, build, kind, value),
      progression: (id) => store.progression(id),
      saveProgression: (id, row) => store.saveProgression(id, row),
      weaponProgressions: (id) => store.weaponProgressions(id),
      saveWeaponProgressions: (id, entries) => store.saveWeaponProgressions(id, entries),
      playerStats: (id) => store.playerStats(id),
      savePlayerStats: (id, entries) => store.savePlayerStats(id, entries),
      lastMatchResult: (id) => store.lastMatchResult(id),
      saveLastMatchResult: (id, json) => store.saveLastMatchResult(id, json, now),
      deleteWeaponProgression: (id, uid) => store.deleteWeaponProgression(id, uid),
      deletePlayerStats: (id) => store.deletePlayerStats(id),
      deleteLastMatchResult: (id) => store.deleteLastMatchResult(id),
      deleteProgression: (id) => store.deleteProgression(id),
      challengeState: (id) => store.challengeState(id),
      saveChallengeState: (id, state) => store.saveChallengeState(id, state),
      prestigeState: (id) => store.prestigeState(id),
      savePrestigeState: (id, state) => store.savePrestigeState(id, state),
    };
    const inv = createInventory(auth, { unlocks: [], unreleasedStoreItems: false });
    const prog = createProgression(auth, inv);

    // Non-weapon UIDs (Highwaymen turret, Frag Grenade) are rejected by grantWeaponXp and ignored in recordMatch/snapshot.
    assert.throws(() => prog.grantWeaponXp(user.id, turret, "1500"));
    assert.throws(() => prog.grantWeaponXp(user.id, frag, "1500"));
    store.saveWeaponProgressions(user.id, [{ weapon_uid: turret, xp: 3000, level: 3 }]);
    assert.equal(prog.get(user.id).weapons[turret], undefined, "legacy non-weapon rows are filtered out");
    prog.recordMatch(user.id, match({ xpGained: 100, weaponXp: { [turret]: 500, [acr]: 1500 } }));
    assert.equal(prog.get(user.id).weapons[turret], undefined);
    assert.equal(prog.get(user.id).weapons[acr].level, 2);

    // Cannot prestige without owning all 29 required base weapons/gadgets.
    assert.equal(prog.get(user.id).prestige.canPrestige, false);
    assert.throws(() => prog.startPrestige(user.id, "main_1963"), /missing required item/u);

    // Grant all Weapons (covers all 29 required items + DLC vault weapons).
    inv.grant(user.id, "Weapons");
    assert.equal(prog.get(user.id).prestige.canPrestige, true);

    // Save a custom loadout using ACR before prestiging.
    const acrLoadout = {
      name: "ACR Class",
      unknown: [0, 0],
      loadout: {
        title: { id: "0".repeat(32), text: "", number: 0 },
        description: { id: "0".repeat(32), text: "", number: 0 },
        primary: { item: acr, attachments: [], mods: [], texture: "" },
        secondary: { item: m9, attachments: [], mods: [], texture: "" },
        skill: "0".repeat(32),
        gadget: frag,
      },
    };
    inv.saveLoadout(user.id, "main_1963", "0", "edit", JSON.stringify(acrLoadout));
    assert.ok(inv.player(user.id, "main_1963").loadouts["0"]);

    // Enter Prestige Track 1: 26 non-starting base items locked in track, starting items stay unlocked, DLC weapons in vault.
    const started = prog.startPrestige(user.id, "main_1963");
    assert.equal(started.prestige.isPrestiging, true);
    assert.equal(started.prestige.canPrestige, false);
    assert.equal(started.prestige.lockedTrackGear.length, 26);
    assert.ok(started.prestige.lockedVaultGear.length > 0);
    assert.ok(!started.prestige.lockedTrackGear.includes(m4a1));
    assert.ok(!started.prestige.lockedTrackGear.includes(m9));
    assert.ok(!started.prestige.lockedTrackGear.includes(frag));
    assert.ok(started.prestige.lockedTrackGear.includes(acr));

    // Cannot start prestige twice, and cannot spend a token with 0 tokens.
    assert.throws(() => prog.startPrestige(user.id, "main_1963"), /already prestiging/u);
    assert.throws(() => prog.unlockPrestigeGear(user.id, acr), /no prestige tokens/u);

    // A saved loadout keeps its locked ACR and can still be renamed; the game server refuses to select it.
    // Locked gear that no saved loadout holds is rejected.
    const tac50 = "6ACD23B05EE02ED30003EAB4FBB06551";
    const tac50Loadout = structuredClone(acrLoadout);
    tac50Loadout.loadout.primary.item = tac50;
    assert.ok(inv.player(user.id, "main_1963").loadouts["0"]);
    inv.saveLoadout(user.id, "main_1963", "0", "edit", JSON.stringify({ ...acrLoadout, name: "Renamed" }));
    assert.throws(() => inv.saveLoadout(user.id, "main_1963", "0", "edit", JSON.stringify(tac50Loadout)), /locked by prestige/u);

    // Advance Track 1 through Tier 1 (14500 XP) -> unlocks TAC-50.
    const step1 = prog.grantPrestigeXp(user.id, "14500");
    assert.equal(step1.prestigeLevelAfter, 2);
    assert.deepEqual(step1.unlockedItems, [tac50]);
    assert.ok(!step1.progression.prestige.lockedTrackGear.includes(tac50));

    // Advance Track 1 past Tier 14 (level 15, 14*14500 total XP) -> earns 1 Prestige Token mid-track.
    const mid = prog.grantPrestigeXp(user.id, String(13 * 14500));
    assert.equal(mid.prestigeLevelAfter, 15);
    assert.equal(mid.tokensGained, 1);
    assert.equal(mid.progression.prestige.tokens, 1);
    assert.ok(mid.progression.prestige.lockedTrackGear.includes(acr));

    // Spend 1 Prestige Token on ACR -> unlocks ACR for this track and decrements token count.
    const spent = prog.unlockPrestigeGear(user.id, acr);
    assert.equal(spent.tokens, 0);
    assert.equal(spent.isVault, false);
    assert.ok(!spent.prestige.lockedTrackGear.includes(acr));
    // Now saving ACR loadout works again!
    inv.saveLoadout(user.id, "main_1963", "0", "edit", JSON.stringify(acrLoadout));
    // Rejects unlocking an item that is already unlocked (and rejects with 0 tokens).
    assert.throws(() => prog.unlockPrestigeGear(user.id, acr), /no prestige tokens/u);

    // Advance to complete Track 1 (with huge overflow XP) -> caps at level 30, earns Tier 21 token,
    // unlocks all vault gear, ends track, and expires unused Prestige Tokens!
    const finish1 = prog.grantPrestigeXp(user.id, "9999999");
    assert.equal(finish1.prestigeLevelAfter, 30);
    assert.equal(finish1.prestigeXpAfter, 29 * 14500);
    assert.equal(finish1.tokensGained, 1);
    assert.equal(finish1.unlockedAllVault, true);
    assert.equal(finish1.trackCompleted, true);
    assert.equal(finish1.progression.prestige.isPrestiging, false);
    assert.equal(finish1.progression.prestige.canPrestige, true);
    assert.equal(finish1.progression.prestige.tokens, 0, "unused Prestige Tokens expire on track completion");

    // Cannot spend token while not prestiging.
    assert.throws(() => prog.unlockPrestigeGear(user.id, acr), /not currently prestiging/u);

    // Enter Track 2 -> ACR is locked again for the new Prestige track!
    const track2 = prog.startPrestige(user.id, "main_1963");
    assert.ok(track2.prestige.lockedTrackGear.includes(acr), "token unlock applies to the active track only");
    assert.equal(track2.prestige.tokens, 0);
  } finally {
    store.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("teams are balanced by a rating that a few minutes of play barely move", async () => {
  const { balanceRating, NEWCOMER } = (await import("../src/skill-rating.cjs")).default;
  const row = minutes => ({ playtime_seconds: minutes * 60, score: minutes * 1800, damage: minutes * 550, kills: 320, deaths: 100, mmr: 50 });
  assert.equal(balanceRating(undefined), NEWCOMER);
  assert.equal(balanceRating({ ...row(0), kills: 0 }), NEWCOMER);
  const [first, some, long] = [3, 60, 600].map(minutes => balanceRating(row(minutes)));
  assert.ok(NEWCOMER < first && first < 175 && first < some && some < long && long > 330, `${first} ${some} ${long}`);
});
