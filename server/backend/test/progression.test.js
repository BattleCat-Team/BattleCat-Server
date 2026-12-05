import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { openAccountStore } from "../src/auth/store.js";
import { createProgression, playerLevelFromXp, weaponLevelFromXp, computeSkillRating, dailyPeriod, drawDailies } from "../src/progression.js";

test("player and weapon XP curves match game assets", () => {
  // BattleCatXP: 4000 + 1000 * level per level (5000 for lv1->2, 6000 for lv2->3)
  assert.equal(playerLevelFromXp(0), 1);
  assert.equal(playerLevelFromXp(4999), 1);
  assert.equal(playerLevelFromXp(5000), 2);
  assert.equal(playerLevelFromXp(11000), 3);

  // WeaponXP: flat 1500 per level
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
    };
    const prog = createProgression(auth);
    const acr = "6ACD23B05EDFC45A000330FD32B42D10";

    const result = prog.recordMatch(user.id, JSON.stringify({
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

    const loaded = prog.get(user.id);
    assert.equal(loaded.level, 2);
    assert.equal(loaded.weapons[acr].level, 101);
    assert.equal(loaded.statHistory.length, 1);
    assert.equal(loaded.lastMatchResult.mapKey, "arena");
    assert.ok(store.inventory(user.id).length >= 1);

    // Character mastery XP unlocks Bronze outfit at level 100 (150,000 XP, 1500 * L)
    const cleaner = "75CD3A246160DE670002FE2E1349B63B";
    const beforeBronze = prog.grantCharacterXp(user.id, cleaner, 1500 * 100 - 1);
    assert.deepEqual(beforeBronze.unlocked, []);
    const atBronze = prog.grantCharacterXp(user.id, cleaner, 1);
    assert.equal(atBronze.unlocked.length, 1);
    assert.ok(store.inventory(user.id).some((entry) => entry.store_uid === atBronze.unlocked[0]));

    // Badge statDeltas unlock tier 1 badge when crossing threshold (Big Head: 10 headshots)
    const bigHeadStat = "7CDDB1A866FEF0560002C4CB44242739";
    const badgeResult = prog.recordMatch(user.id, JSON.stringify({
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

    // Reset single weapon
    let after = prog.reset(user.id, `weapons:${acr}`);
    assert.equal(after.weapons[acr], undefined);
    assert.equal(after.weapons[m4a1].level, 3);
    assert.equal(after.level, 2);

    // Reset player level only
    after = prog.reset(user.id, "player");
    assert.equal(after.level, 1);
    assert.equal(after.xp, 0);
    assert.equal(after.weapons[m4a1].level, 3);
    assert.equal(after.statHistory.length, 2);

    // Reset badges only
    after = prog.reset(user.id, "badges");
    assert.deepEqual(after.stats, {});
    assert.equal(after.weapons[m4a1].level, 3);

    // Reset all
    after = prog.reset(user.id, "all");
    assert.equal(after.level, 1);
    assert.deepEqual(after.weapons, {});
    assert.deepEqual(after.stats, {});
    assert.equal(after.statHistory.length, 0);
    assert.equal(after.lastMatchResult, null);
  } finally {
    store.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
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
    const auth = new Proxy(store, { get: (target, key) => key === "findAccount" ? (id) => target.findById(id)
      : key === "saveLastMatchResult" ? (id, json) => target.saveLastMatchResult(id, json, 0) : target[key] });
    const prog = createProgression(auth);
    const [easy] = prog.get(user.id).dailyChallenges;
    const stat = JSON.parse(store.challengeState(user.id)).daily.challenges[0].statUid;
    const daily = prog.recordMatch(user.id, JSON.stringify({ xpGained: 100, statDeltas: { [stat]: easy.threshold } }));
    assert.equal(daily.dailyXp, 5000);
    assert.equal(daily.xpAfter, 5100);
    assert.ok(daily.progression.dailyChallenges[0].completed);
    assert.equal(prog.recordMatch(user.id, JSON.stringify({ statDeltas: { [stat]: easy.threshold } })).dailyXp, 0);

    const statGroup = JSON.parse(fs.readFileSync(new URL("../../../data/content/progression.json", import.meta.url)))
      .legacyChallenges.find(({ optIn, rewardStoreUids }) => !optIn && rewardStoreUids.length);
    const unlocked = prog.recordMatch(user.id, JSON.stringify({ statDeltas: { [statGroup.statUid]: statGroup.threshold } }));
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
